//! Filesystem facade for the shell.
//!
//! [`ShellFs`] keeps the method surface of [`RamFs`] but can also forward every
//! operation to a [`Vfs`] implementation. In a userland process the platform
//! implements [`Vfs`] with Linux-ABI syscalls (`openat`/`read`/`write`/
//! `getdents64`/`mkdirat`/`unlinkat`); in kernel/bootloader builds the RAMFS
//! implementation is used unchanged, so the shell commands never care which
//! one is active.
//!
//! Path resolution is pure string work and always local (`/` + cwd), so the
//! facade does not depend on any kernel type.
use alloc::string::String;
use alloc::vec::Vec;

use crate::ramfs::{DirEntry, FsError, RamFs};

/// Writable filesystem backed by platform syscalls.
///
/// All paths are absolute and normalised (the shell resolves them first).
/// Implementations are process-global (`&'static`), hence `Sync`.
pub trait Vfs: Sync {
    fn exists(&self, path: &str) -> bool;
    fn is_dir(&self, path: &str) -> bool;
    fn is_file(&self, path: &str) -> bool;
    fn list(&self, dir: &str) -> Vec<DirEntry>;
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    fn size(&self, path: &str) -> Option<u64>;
    fn write(&self, path: &str, data: &[u8]) -> Result<(), FsError>;
    fn touch(&self, path: &str) -> Result<(), FsError>;
    fn mkdir(&self, path: &str) -> Result<(), FsError>;
    fn remove(&self, path: &str) -> Result<(), FsError>;
    fn rename(&self, from: &str, to: &str) -> Result<(), FsError>;

    /// Flush one file (or directory) to stable storage (`fsync`).
    ///
    /// In-memory filesystems have nothing to flush; the process VFS overrides
    /// this so the package registry and installed files survive a reboot.
    fn sync(&self, _path: &str) -> Result<(), FsError> {
        Ok(())
    }

    /// First `max` bytes of `path` (default: read the file and truncate).
    ///
    /// Tool discovery only needs the ELF magic; implementations with syscall
    /// access should override this so a 1 MiB BusyBox on `/disk/bin` does not
    /// land in the shell's bump heap on every `run`/`tools` lookup.
    fn read_prefix(&self, path: &str, max: usize) -> Option<Vec<u8>> {
        self.read(path).map(|mut data| {
            data.truncate(max);
            data
        })
    }

    /// Statistics for the `mem` command (0 when not tracked).
    fn entries(&self) -> usize {
        0
    }
    fn files(&self) -> usize {
        0
    }
    fn dirs(&self) -> usize {
        0
    }
    fn used_bytes(&self) -> u64 {
        0
    }
}

/// Shell-visible filesystem: RAMFS (kernel/bootloader) or a VFS facade.
#[derive(Clone)]
pub enum ShellFs {
    /// Writable in-memory filesystem (bootloader, kernel fallback, tests).
    Ram(RamFs),
    /// Platform VFS behind syscalls (userland process).
    Vfs(&'static dyn Vfs),
}

impl Default for ShellFs {
    fn default() -> Self {
        Self::ram(RamFs::new())
    }
}

impl ShellFs {
    pub fn ram(fs: RamFs) -> Self {
        Self::Ram(fs)
    }

    pub fn vfs(vfs: &'static dyn Vfs) -> Self {
        Self::Vfs(vfs)
    }

    pub fn is_vfs(&self) -> bool {
        matches!(self, Self::Vfs(_))
    }

    /// The RAMFS behind this facade, when there is one.
    pub fn as_ram(&self) -> Option<&RamFs> {
        match self {
            Self::Ram(fs) => Some(fs),
            Self::Vfs(_) => None,
        }
    }

    /// The VFS behind this facade, when there is one.
    pub fn as_vfs(&self) -> Option<&'static dyn Vfs> {
        match self {
            Self::Vfs(vfs) => Some(*vfs),
            Self::Ram(_) => None,
        }
    }

    /// Normalise `path` against `cwd` (pure string work, no syscall).
    pub fn resolve(&self, path: &str, cwd: &str) -> String {
        resolve_path(path, cwd)
    }

    pub fn exists(&self, path: &str) -> bool {
        match self {
            Self::Ram(fs) => fs.exists(path),
            Self::Vfs(vfs) => vfs.exists(path),
        }
    }

    pub fn is_dir(&self, path: &str) -> bool {
        match self {
            Self::Ram(fs) => fs.is_dir(path),
            Self::Vfs(vfs) => vfs.is_dir(path),
        }
    }

    pub fn is_file(&self, path: &str) -> bool {
        match self {
            Self::Ram(fs) => fs.is_file(path),
            Self::Vfs(vfs) => vfs.is_file(path),
        }
    }

    pub fn list(&self, dir: &str) -> Vec<DirEntry> {
        match self {
            Self::Ram(fs) => fs.list(dir),
            Self::Vfs(vfs) => vfs.list(dir),
        }
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        match self {
            Self::Ram(fs) => fs.read(path).map(|bytes| bytes.to_vec()),
            Self::Vfs(vfs) => vfs.read(path),
        }
    }

    /// First `max` bytes of a file (see [`Vfs::read_prefix`]).
    pub fn read_prefix(&self, path: &str, max: usize) -> Option<Vec<u8>> {
        match self {
            Self::Ram(fs) => fs.read(path).map(|bytes| {
                let mut data = bytes.to_vec();
                data.truncate(max);
                data
            }),
            Self::Vfs(vfs) => vfs.read_prefix(path, max),
        }
    }

    pub fn size(&self, path: &str) -> Option<u64> {
        match self {
            Self::Ram(fs) => fs.size(path),
            Self::Vfs(vfs) => vfs.size(path),
        }
    }

    pub fn write(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        match self {
            Self::Ram(fs) => fs.write(path, data),
            Self::Vfs(vfs) => vfs.write(path, data),
        }
    }

    pub fn touch(&mut self, path: &str) -> Result<(), FsError> {
        match self {
            Self::Ram(fs) => fs.touch(path),
            Self::Vfs(vfs) => vfs.touch(path),
        }
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        match self {
            Self::Ram(fs) => fs.mkdir(path),
            Self::Vfs(vfs) => vfs.mkdir(path),
        }
    }

    pub fn remove(&mut self, path: &str) -> Result<(), FsError> {
        match self {
            Self::Ram(fs) => fs.remove(path),
            Self::Vfs(vfs) => vfs.remove(path),
        }
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        match self {
            Self::Ram(fs) => fs.rename(from, to),
            Self::Vfs(vfs) => vfs.rename(from, to),
        }
    }

    /// Flush `path` to stable storage (`fsync`; no-op for the RAMFS).
    pub fn sync(&mut self, path: &str) -> Result<(), FsError> {
        match self {
            Self::Ram(_) => Ok(()),
            Self::Vfs(vfs) => vfs.sync(path),
        }
    }

    pub fn entries(&self) -> usize {
        match self {
            Self::Ram(fs) => fs.entries(),
            Self::Vfs(vfs) => vfs.entries(),
        }
    }

    pub fn files(&self) -> usize {
        match self {
            Self::Ram(fs) => fs.files(),
            Self::Vfs(vfs) => vfs.files(),
        }
    }

    pub fn dirs(&self) -> usize {
        match self {
            Self::Ram(fs) => fs.dirs(),
            Self::Vfs(vfs) => vfs.dirs(),
        }
    }

    pub fn used_bytes(&self) -> u64 {
        match self {
            Self::Ram(fs) => fs.used_bytes(),
            Self::Vfs(vfs) => vfs.used_bytes(),
        }
    }
}

/// Normalise `path` against `cwd`: absolute, no `.`/`..`, no trailing slash.
pub fn resolve_path(path: &str, cwd: &str) -> String {
    let combined = if path.starts_with('/') {
        String::from(path)
    } else {
        let cwd = if cwd.is_empty() || !cwd.starts_with('/') {
            "/"
        } else {
            cwd
        };
        if cwd == "/" {
            alloc::format!("/{path}")
        } else {
            alloc::format!("{cwd}/{path}")
        }
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in combined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return String::from("/");
    }
    let mut out = String::new();
    for part in parts {
        out.push('/');
        out.push_str(part);
    }
    out
}
