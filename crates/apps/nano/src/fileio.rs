//! File access for the editor app.
//!
//! The loadable app has no `std::fs`. Like `terminal.elf` and the settings app
//! it receives the kernel mount table through the ABI-v2 `set_data` payload
//! (`RKOSMNT1`: magic, initramfs pointer/length, mount table pointer/length).
//! [`NanoIo`] reads from the mounts and from the read-only initramfs, and
//! writes only into a writable mount (e.g. `/disk`).
//!
//! [`FileIo`] keeps the editor testable on the host with [`MemoryIo`].
use alloc::string::String;
use alloc::vec::Vec;

use rkos_terminal::mount::find_mount;
use rkos_terminal::mount::Mount;
use rkos_terminal::ReadOnlyFs;

/// File operations used by the editor.
pub trait FileIo {
    /// Read a whole file.
    fn read(&self, path: &str) -> Result<Vec<u8>, String>;
    /// Create or replace a file.
    fn write(&self, path: &str, data: &[u8]) -> Result<(), String>;
}

/// Read-only view over the kernel's initramfs (for `/etc`, `/bin`, ...).
pub struct InitRamFsView {
    fs: rkos_initramfs::InitRamFs<'static>,
}

impl InitRamFsView {
    /// Wrap a parsed initramfs image.
    pub fn new(fs: rkos_initramfs::InitRamFs<'static>) -> Self {
        Self { fs }
    }
}

impl ReadOnlyFs for InitRamFsView {
    fn is_dir(&self, path: &str) -> bool {
        self.fs.is_dir(path)
    }

    fn list(&self, dir: &str) -> Vec<String> {
        self.fs
            .list_dir(dir)
            .into_iter()
            .map(|entry| String::from(entry.name))
            .collect()
    }

    fn read<'a>(&'a self, path: &str) -> Option<&'a [u8]> {
        self.fs.lookup(path)
    }

    fn size(&self, path: &str) -> Option<u64> {
        self.fs.file_size(path)
    }
}

/// File access through the shell mount table and the initramfs.
#[derive(Clone, Copy, Default)]
pub struct NanoIo {
    /// Writable mounts from the kernel (`/disk`, ...).
    pub mounts: &'static [Mount],
    /// Read-only initramfs view.
    pub initramfs: Option<&'static dyn ReadOnlyFs>,
}

impl NanoIo {
    /// No filesystem at all (until the kernel hands over the payload).
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn with_mounts(mounts: &'static [Mount]) -> Self {
        Self {
            mounts,
            initramfs: None,
        }
    }

    /// Whether any read source is available.
    pub fn available(&self) -> bool {
        !self.mounts.is_empty() || self.initramfs.is_some()
    }
}

impl FileIo for NanoIo {
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        if let Some(mounted) = find_mount(self.mounts, path) {
            if mounted.fs.is_dir(path) {
                return Err(String::from("ist ein Verzeichnis"));
            }
            return mounted
                .fs
                .read(path)
                .ok_or_else(|| String::from("nicht gefunden"));
        }
        if let Some(ro) = self.initramfs {
            if let Some(bytes) = ro.read(path) {
                return Ok(bytes.to_vec());
            }
            if ro.is_dir(path) {
                return Err(String::from("ist ein Verzeichnis"));
            }
        }
        Err(String::from("nicht gefunden"))
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), String> {
        if let Some(mounted) = find_mount(self.mounts, path) {
            return mounted
                .fs
                .write(path, data)
                .map_err(|error| String::from(error.as_str()));
        }
        if let Some(ro) = self.initramfs {
            if ro.read(path).is_some() || ro.is_dir(path) {
                return Err(String::from("read-only filesystem"));
            }
        }
        Err(String::from("kein /disk gemountet"))
    }
}

/// In-memory filesystem for host tests.
#[cfg(test)]
#[derive(Default)]
pub struct MemoryIo {
    files: std::cell::RefCell<std::collections::BTreeMap<String, Vec<u8>>>,
}

#[cfg(test)]
impl MemoryIo {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_file(path: &str, content: &[u8]) -> Self {
        let io = Self::new();
        io.files
            .borrow_mut()
            .insert(String::from(path), content.to_vec());
        io
    }

    pub fn content(&self, path: &str) -> Option<Vec<u8>> {
        self.files.borrow().get(path).cloned()
    }
}

#[cfg(test)]
impl FileIo for MemoryIo {
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        self.files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| String::from("nicht gefunden"))
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.files
            .borrow_mut()
            .insert(String::from(path), data.to_vec());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_roundtrip() {
        let io = MemoryIo::new();
        assert_eq!(io.read("/disk/x").unwrap_err(), "nicht gefunden");
        io.write("/disk/x", b"hallo").unwrap();
        assert_eq!(io.read("/disk/x").unwrap(), b"hallo");
        assert_eq!(io.content("/disk/x").unwrap(), b"hallo");
    }

    #[test]
    fn without_mounts_writes_fail_cleanly() {
        let io = NanoIo::empty();
        assert!(!io.available());
        assert_eq!(io.read("/disk/x").unwrap_err(), "nicht gefunden");
        assert_eq!(
            io.write("/disk/x", b"x").unwrap_err(),
            "kein /disk gemountet"
        );
    }
}
