//! Adapters that expose other rkos filesystem implementations through the
//! [`Fs`] interface, so the VFS is the single filesystem API.
//!
//! [`TerminalFs`] wraps the shell's [`rkos_terminal::ramfs::RamFs`]. The shell
//! keeps using its own type; mounting the very same object in the kernel VFS
//! only needs this thin translation layer; the system package is adapted in
//! [`crate::pkgfs`].

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::FileStat;
use rkos_terminal::ramfs::{FsError, RamFs as TermRamFs};

use crate::ramfs::{encode_dir, DirEntry, FileKind, Fs, Inode, RawEntry, ROOT_INO};

/// Adapter: [`rkos_terminal::ramfs::RamFs`] as an [`Fs`].
///
/// The terminal filesystem is path based and knows inode numbers only in its
/// metadata; this adapter keeps a path↔inode table so the VFS can use its
/// normal inode-based interface.
pub struct TerminalFs {
    inner: RefCell<TermRamFs>,
    paths: RefCell<BTreeMap<Inode, String>>,
    root_ino: Inode,
}

impl TerminalFs {
    /// Wrap an existing shell filesystem.
    pub fn new(inner: TermRamFs) -> Self {
        let root_ino = inner
            .metadata("/")
            .map(|meta| meta.inode)
            .unwrap_or(ROOT_INO);
        let mut paths = BTreeMap::new();
        paths.insert(root_ino, String::from("/"));
        Self {
            inner: RefCell::new(inner),
            paths: RefCell::new(paths),
            root_ino,
        }
    }

    /// Create a fresh shell filesystem (`/`, `/home`, `/tmp`, `/bin`).
    pub fn new_empty() -> Self {
        Self::new(TermRamFs::new())
    }

    /// Borrow the inner shell filesystem (setup/inspection).
    pub fn with_ramfs<R>(&self, f: impl FnOnce(&mut TermRamFs) -> R) -> R {
        f(&mut self.inner.borrow_mut())
    }

    fn remember(&self, path: &str, ino: Inode) {
        self.paths.borrow_mut().insert(ino, String::from(path));
    }

    fn path_of(&self, ino: Inode) -> Result<String, Errno> {
        self.paths.borrow().get(&ino).cloned().ok_or(Errno::NoEnt)
    }

    fn stat_of(&self, path: &str) -> Result<FileStat, Errno> {
        let meta = self.inner.borrow().metadata(path).ok_or(Errno::NoEnt)?;
        Ok(FileStat {
            size: meta.size,
            mode: if meta.is_dir {
                0o040000 | 0o755
            } else {
                0o100000 | 0o644
            },
            ino: meta.inode,
            nlink: 1,
            is_dir: meta.is_dir,
        })
    }
}

fn map_error(error: FsError) -> Errno {
    match error {
        FsError::NotFound => Errno::NoEnt,
        FsError::Exists => Errno::Exists,
        FsError::NotADirectory => Errno::NotDir,
        FsError::IsADirectory => Errno::IsDir,
        FsError::IsRoot => Errno::Inval,
        FsError::NoSpace => Errno::NoSpc,
        FsError::InvalidPath => Errno::Inval,
    }
}

impl Fs for TerminalFs {
    fn lookup(&self, path: &str) -> Result<Inode, Errno> {
        let meta = self.inner.borrow().metadata(path).ok_or(Errno::NoEnt)?;
        self.remember(path, meta.inode);
        Ok(meta.inode)
    }

    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let path = self.path_of(ino)?;
        let inner = self.inner.borrow();
        let data = inner.read(&path).ok_or(Errno::NoEnt)?;
        let off = usize::try_from(off).map_err(|_| Errno::Inval)?;
        if off >= data.len() {
            return Ok(0);
        }
        let count = buf.len().min(data.len() - off);
        buf[..count].copy_from_slice(&data[off..off + count]);
        Ok(count)
    }

    fn readdir(&self, ino: Inode, off: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let path = self.path_of(ino)?;
        let inner = self.inner.borrow();
        let is_dir = inner.is_dir(&path);
        if !is_dir {
            return Err(Errno::NotDir);
        }
        let parent_path = crate::path::parent(&path).unwrap_or("/");
        let parent_ino = inner
            .metadata(parent_path)
            .map(|meta| meta.inode)
            .unwrap_or(self.root_ino);
        let mut entries = Vec::new();
        entries.push(RawEntry {
            name: String::from("."),
            ino,
            kind: FileKind::Directory,
        });
        entries.push(RawEntry {
            name: String::from(".."),
            ino: parent_ino,
            kind: FileKind::Directory,
        });
        for entry in inner.list(&path) {
            let child_path = if path == "/" {
                alloc::format!("/{}", entry.name)
            } else {
                alloc::format!("{path}/{}", entry.name)
            };
            self.remember(&child_path, entry.inode);
            entries.push(RawEntry {
                name: entry.name,
                ino: entry.inode,
                kind: if entry.is_dir {
                    FileKind::Directory
                } else {
                    FileKind::Regular
                },
            });
        }
        encode_dir(&entries, off, out)
    }

    fn stat(&self, ino: Inode) -> Result<FileStat, Errno> {
        let path = self.path_of(ino)?;
        self.stat_of(&path)
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        let path = self.path_of(ino)?;
        let inner = self.inner.borrow();
        if inner.is_dir(&path) {
            Ok(FileKind::Directory)
        } else if inner.is_file(&path) {
            Ok(FileKind::Regular)
        } else {
            Err(Errno::NoEnt)
        }
    }

    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        let path = self.path_of(ino)?;
        let inner = self.inner.borrow();
        if !inner.is_dir(&path) {
            return Err(Errno::NotDir);
        }
        let listing = inner.list(&path);
        let mut result = Vec::with_capacity(listing.len());
        for entry in listing {
            let child_path = if path == "/" {
                alloc::format!("/{}", entry.name)
            } else {
                alloc::format!("{path}/{}", entry.name)
            };
            self.remember(&child_path, entry.inode);
            result.push(DirEntry {
                name: entry.name,
                ino: entry.inode,
                kind: if entry.is_dir {
                    FileKind::Directory
                } else {
                    FileKind::Regular
                },
                size: entry.size,
            });
        }
        Ok(result)
    }

    fn write(&self, ino: Inode, off: u64, buf: &[u8]) -> Result<usize, Errno> {
        let path = self.path_of(ino)?;
        let mut inner = self.inner.borrow_mut();
        let existing = inner.read(&path).ok_or(Errno::NoEnt)?.to_vec();
        let off = usize::try_from(off).map_err(|_| Errno::Inval)?;
        let end = off.checked_add(buf.len()).ok_or(Errno::Inval)?;
        let mut data = existing;
        if data.len() < end {
            data.resize(end, 0);
        }
        data[off..end].copy_from_slice(buf);
        inner.write(&path, &data).map_err(map_error)?;
        Ok(buf.len())
    }

    fn truncate(&self, ino: Inode, size: u64) -> Result<(), Errno> {
        let path = self.path_of(ino)?;
        let size = usize::try_from(size).map_err(|_| Errno::Inval)?;
        let mut inner = self.inner.borrow_mut();
        let mut data = inner.read(&path).ok_or(Errno::NoEnt)?.to_vec();
        data.resize(size, 0);
        inner.write(&path, &data).map_err(map_error)
    }

    fn create(&self, path: &str, _mode: u32) -> Result<Inode, Errno> {
        self.inner.borrow_mut().touch(path).map_err(map_error)?;
        let ino = self.lookup(path)?;
        Ok(ino)
    }

    fn mkdir(&self, path: &str, _mode: u32) -> Result<Inode, Errno> {
        self.inner.borrow_mut().mkdir(path).map_err(map_error)?;
        self.lookup(path)
    }

    fn unlink(&self, path: &str) -> Result<(), Errno> {
        let mut inner = self.inner.borrow_mut();
        if inner.is_dir(path) && !inner.list(path).is_empty() {
            return Err(Errno::Busy);
        }
        inner.remove(path).map_err(map_error)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        let mut inner = self.inner.borrow_mut();
        if inner.exists(to) {
            return Err(Errno::Exists);
        }
        inner.rename(from, to).map_err(map_error)?;
        drop(inner);
        // The inode numbers survive a rename; update the cached paths.
        let mut paths = self.paths.borrow_mut();
        let prefix = alloc::format!("{from}/");
        for path in paths.values_mut() {
            if *path == from {
                *path = String::from(to);
            } else if let Some(rest) = path.strip_prefix(&prefix) {
                *path = alloc::format!("{to}/{rest}");
            }
        }
        Ok(())
    }

    fn fsync(&self, _ino: Inode) -> Result<(), Errno> {
        Ok(())
    }

    fn is_writable(&self) -> bool {
        true
    }
}

impl From<TerminalFs> for Arc<dyn Fs> {
    fn from(fs: TerminalFs) -> Self {
        Arc::new(fs)
    }
}

impl<'a> From<&'a TerminalFs> for &'a dyn Fs {
    fn from(fs: &'a TerminalFs) -> Self {
        fs
    }
}
