//! VFS facade used by framework apps (`openat`/`read`/`write`/...).

use alloc::string::String;
use alloc::vec::Vec;

use rkos_terminal::mount::{Mount, MountError, MountFs};
use rkos_terminal::ramfs::{DirEntry, FsError};
use rkos_terminal::Vfs;

/// Process VFS implementation.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[derive(Clone, Copy)]
pub struct ProcessVfs;

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
impl Vfs for ProcessVfs {
    fn exists(&self, path: &str) -> bool {
        path == "/" || sys::stat(path).is_some()
    }

    fn is_dir(&self, path: &str) -> bool {
        path == "/" || sys::stat(path).map_or(false, |(mode, _)| mode & 0o170000 == 0o040000)
    }

    fn is_file(&self, path: &str) -> bool {
        sys::stat(path).map_or(false, |(mode, _)| mode & 0o170000 == 0o100000)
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

    fn size(&self, path: &str) -> Option<u64> {
        sys::stat(path).map(|(_, size)| size)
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
}

/// `MountFs` adapter for the old `SettingsApp` API: one mount at `/`.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[derive(Clone, Copy)]
pub struct ProcessMount;

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
impl MountFs for ProcessMount {
    fn is_dir(&self, path: &str) -> bool {
        path == "/" || sys::stat(path).map_or(false, |(mode, _)| mode & 0o170000 == 0o040000)
    }
    fn list(&self, dir: &str) -> Vec<String> {
        sys::list_dir(dir).unwrap_or_default()
    }
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        sys::read_file(path)
    }
    fn size(&self, path: &str) -> Option<u64> {
        sys::stat(path).map(|(_, size)| size)
    }
    fn write(&self, path: &str, data: &[u8]) -> Result<(), MountError> {
        sys::write_file(path, data).map_err(|_| MountError::Io)
    }
    fn mkdir(&self, path: &str) -> Result<(), MountError> {
        sys::mkdir(path).map_err(|_| MountError::Io)
    }
    fn remove(&self, path: &str) -> Result<(), MountError> {
        sys::remove(path).map_err(|_| MountError::Io)
    }
}

/// Mount table for the root VFS used by `SettingsApp`/legacy App UIs.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub static ROOT_MOUNTS: [Mount; 1] = [Mount {
    prefix: "",
    fs: &ProcessMount,
}];

/// Read-only random-access file for streaming assets (process only).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub use sys::File;

/// Read a file (host: None; process: VFS).
pub fn read_file(path: &str) -> Option<Vec<u8>> {
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    {
        sys::read_file(path)
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    {
        let _ = path;
        None
    }
}

/// Write a file (host: error; process: VFS).
pub fn create_dir(path: &str) -> Result<(), ()> {
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    {
        sys::mkdir(path).map_err(|_| ())
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    {
        let _ = path;
        Err(())
    }
}

pub fn write_file(path: &str, data: &[u8]) -> Result<(), ()> {
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    {
        sys::write_file(path, data).map_err(|_| ())
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    {
        let _ = (path, data);
        Err(())
    }
}

/// Keep `String` linked for generated apps.
#[allow(dead_code)]
fn _keep(_: String) {}

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub mod sys;
