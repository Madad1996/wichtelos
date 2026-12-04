//! Writable RAM filesystem (`TmpFs`) used for `/tmp`, `/run` and the writable
//! upper layer of the root overlay.
//!
//! [`TmpFs`] is a thin, interior-mutable wrapper around [`crate::ramfs::RamFs`].
//! The `RefCell` is what lets it implement the `&self` write operations of
//! [`Fs`]: open file descriptions hold an `Arc<dyn Fs>` and can write without
//! a `&mut` borrow of the mount. The kernel is single-threaded, so `RefCell`
//! (not a mutex) is sufficient.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::FileStat;

use crate::ramfs::{DirEntry, FileKind, Fs, Inode, RamFs};

/// Writable in-memory filesystem.
pub struct TmpFs {
    inner: RefCell<RamFs>,
}

impl TmpFs {
    /// Create an empty filesystem (contains only `/`).
    pub fn new() -> Self {
        Self {
            inner: RefCell::new(RamFs::new()),
        }
    }

    /// Wrap an existing [`RamFs`] tree.
    pub fn from_ramfs(fs: RamFs) -> Self {
        Self {
            inner: RefCell::new(fs),
        }
    }

    /// Run `f` with mutable access to the underlying tree, e.g. for bulk
    /// setup. The mount table only exposes the `Fs` interface afterwards.
    pub fn with_ramfs<R>(&self, f: impl FnOnce(&mut RamFs) -> R) -> R {
        f(&mut self.inner.borrow_mut())
    }

    /// Number of nodes including the root (diagnostics/tests).
    pub fn node_count(&self) -> usize {
        self.inner.borrow().node_count()
    }

    fn ram(&self) -> core::cell::Ref<'_, RamFs> {
        self.inner.borrow()
    }
}

impl Default for TmpFs {
    fn default() -> Self {
        Self::new()
    }
}

impl Fs for TmpFs {
    fn lookup(&self, path: &str) -> Result<Inode, Errno> {
        self.ram().lookup_ino(path)
    }

    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.ram().read(ino, off, buf)
    }

    fn readdir(&self, ino: Inode, off: u64, out: &mut [u8]) -> Result<usize, Errno> {
        self.ram().readdir(ino, off, out)
    }

    fn stat(&self, ino: Inode) -> Result<FileStat, Errno> {
        self.ram().stat(ino)
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        self.ram().kind(ino)
    }

    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        self.ram().list(ino)
    }

    fn write(&self, ino: Inode, off: u64, buf: &[u8]) -> Result<usize, Errno> {
        self.inner.borrow_mut().write_at(ino, off, buf)
    }

    fn truncate(&self, ino: Inode, size: u64) -> Result<(), Errno> {
        self.inner.borrow_mut().set_size(ino, size)
    }

    fn create(&self, path: &str, mode: u32) -> Result<Inode, Errno> {
        self.inner.borrow_mut().make_file(path, mode)
    }

    fn mkdir(&self, path: &str, mode: u32) -> Result<Inode, Errno> {
        self.inner.borrow_mut().make_dir(path, mode)
    }

    fn unlink(&self, path: &str) -> Result<(), Errno> {
        let mut inner = self.inner.borrow_mut();
        match inner.remove_file(path) {
            Ok(()) => Ok(()),
            // `unlink` only removes non-directories; `remove` semantics in the
            // VFS should also delete empty directories.
            Err(Errno::IsDir) => inner.remove_dir(path),
            Err(error) => Err(error),
        }
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        self.inner.borrow_mut().move_path(from, to)
    }

    fn fsync(&self, _ino: Inode) -> Result<(), Errno> {
        Ok(())
    }

    fn is_writable(&self) -> bool {
        true
    }
}

impl From<TmpFs> for Arc<dyn Fs> {
    fn from(fs: TmpFs) -> Self {
        Arc::new(fs)
    }
}

impl<'a> From<&'a TmpFs> for &'a dyn Fs {
    fn from(fs: &'a TmpFs) -> Self {
        fs
    }
}
