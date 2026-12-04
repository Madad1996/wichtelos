//! Adapter from a loadable module's [`FsOps`] table to the kernel [`Fs`] trait.
//!
//! The module ABI is path- and handle-based; the VFS is inode-based. This
//! adapter keeps a path↔inode table (just like the old FAT inode table) and
//! opens a module handle for each read/write/stat/readdir operation. It never
//! interprets filesystem-specific structures.
//!
//! Module paths are absolute paths *inside the mounted namespace*; the VFS
//! passes the mount-relative path (`""`/`"/"` at the root, `/foo` below).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::FileStat;
use rkos_module_abi::{FsFileType, FsOps, FsStat};

use crate::path;
use crate::ramfs::{encode_dir, DirEntry, FileKind, Fs, Inode, RawEntry, ROOT_INO};

const O_RDONLY: u32 = 0;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100;
const O_TRUNC: u32 = 0o1000;
const READDIR_CHUNK: usize = 4096;

/// One module-backed mount.
pub struct ModuleFs {
    ops: &'static FsOps,
    state: RefCell<State>,
    /// One module handle per inode, opened lazily and reused for reads/writes.
    /// The old implementation opened+closed a module handle for every 512-byte
    /// chunk, which exhausted the module's 64-entry handle table on large
    /// files (EBADF after 58 chunks).
    handles: RefCell<BTreeMap<Inode, i32>>,
}

struct State {
    next_ino: Inode,
    by_path: BTreeMap<String, Inode>,
    paths: BTreeMap<Inode, String>,
}

impl ModuleFs {
    /// Create a mount view over `ops`; the root is inode 1.
    pub fn new(ops: &'static FsOps) -> Self {
        let mut by_path = BTreeMap::new();
        by_path.insert(String::from("/"), ROOT_INO);
        let mut paths = BTreeMap::new();
        paths.insert(ROOT_INO, String::from("/"));
        Self {
            ops,
            state: RefCell::new(State {
                next_ino: ROOT_INO + 1,
                by_path,
                paths,
            }),
            handles: RefCell::new(BTreeMap::new()),
        }
    }

    fn ino_for(&self, path: &str) -> Inode {
        let mut state = self.state.borrow_mut();
        if let Some(ino) = state.by_path.get(path) {
            return *ino;
        }
        let ino = state.next_ino;
        state.next_ino = state.next_ino.wrapping_add(1).max(ROOT_INO + 1);
        state.by_path.insert(String::from(path), ino);
        state.paths.insert(ino, String::from(path));
        ino
    }

    fn path_for(&self, ino: Inode) -> Result<String, Errno> {
        self.state
            .borrow()
            .paths
            .get(&ino)
            .cloned()
            .ok_or(Errno::NoEnt)
    }

    fn forget_prefix(&self, path: &str) {
        let prefix = alloc::format!("{path}/");
        let mut state = self.state.borrow_mut();
        let remove: Vec<String> = state
            .by_path
            .keys()
            .filter(|candidate| candidate.as_str() == path || candidate.starts_with(&prefix))
            .cloned()
            .collect();
        for candidate in remove {
            if let Some(ino) = state.by_path.remove(&candidate) {
                state.paths.remove(&ino);
            }
        }
    }

    fn rename_prefix(&self, from: &str, to: &str) {
        let prefix = alloc::format!("{from}/");
        let mut state = self.state.borrow_mut();
        let moves: Vec<(String, String, Inode)> = state
            .by_path
            .iter()
            .filter(|(path, _)| path.as_str() == from || path.starts_with(&prefix))
            .map(|(path, ino)| {
                let new_path = if path == from {
                    String::from(to)
                } else {
                    alloc::format!("{to}/{}", &path[from.len() + 1..])
                };
                (path.clone(), new_path, *ino)
            })
            .collect();
        for (old, new, ino) in moves {
            state.by_path.remove(&old);
            state.paths.insert(ino, new.clone());
            state.by_path.insert(new, ino);
        }
    }

    fn stat_path(&self, path: &str) -> Result<FsStat, Errno> {
        let cpath = cpath(path)?;
        let mut stat = FsStat::default();
        let result = (self.ops.stat)(cpath.as_ptr(), &mut stat);
        if result < 0 {
            Err(errno(result))
        } else {
            Ok(stat)
        }
    }

    fn open_handle(&self, path: &str, flags: u32, mode: u32) -> Result<i32, Errno> {
        let cpath = cpath(path)?;
        let handle = (self.ops.open)(cpath.as_ptr(), flags, mode);
        if handle < 0 {
            Err(errno(handle))
        } else {
            Ok(handle)
        }
    }

    fn close_handle(&self, handle: i32) {
        if handle >= 0 {
            let _ = (self.ops.close)(handle);
        }
    }

    /// Open one module handle per inode and keep it for all chunk reads/writes.
    fn handle_for(&self, ino: Inode, path: &str, flags: u32) -> Result<i32, Errno> {
        if let Some(handle) = self.handles.borrow().get(&ino).copied() {
            return Ok(handle);
        }
        let handle = self.open_handle(path, flags, 0)?;
        self.handles.borrow_mut().insert(ino, handle);
        Ok(handle)
    }

    fn forget_handles(&self) {
        let handles = core::mem::take(&mut *self.handles.borrow_mut());
        for (_, handle) in handles {
            self.close_handle(handle);
        }
    }

    fn read_dir(&self, path: &str) -> Result<Vec<(String, u8)>, Errno> {
        let handle = self.open_handle(path, O_RDONLY, 0)?;
        let mut result = Vec::new();
        let mut offset = 0u64;
        let mut buffer = alloc::vec![0u8; READDIR_CHUNK];
        loop {
            let read = (self.ops.readdir)(handle, offset, buffer.as_mut_ptr(), buffer.len());
            if read < 0 {
                self.close_handle(handle);
                return Err(errno(read as i32));
            }
            let read = read as usize;
            if read == 0 {
                break;
            }
            if read > buffer.len() {
                self.close_handle(handle);
                return Err(Errno::Io);
            }
            offset += read as u64;
            let mut at = 0usize;
            while at + 5 <= read {
                let kind = buffer[at];
                let mut len_bytes = [0u8; 4];
                len_bytes.copy_from_slice(&buffer[at + 1..at + 5]);
                let len = u32::from_le_bytes(len_bytes) as usize;
                at += 5;
                if at + len > read {
                    self.close_handle(handle);
                    return Err(Errno::Inval);
                }
                let name = core::str::from_utf8(&buffer[at..at + len]).map_err(|_| Errno::Inval)?;
                result.push((String::from(name), kind));
                at += len;
            }
            if read < buffer.len() {
                // A short read is allowed to be the end of the directory; the
                // next round with the new offset will return 0.
            }
        }
        self.close_handle(handle);
        Ok(result)
    }

    fn file_stat(&self, ino: Inode, stat: FsStat) -> FileStat {
        FileStat {
            size: stat.size,
            mode: stat.mode,
            ino,
            nlink: if stat.file_type == FsFileType::Directory as u32 {
                2
            } else {
                1
            },
            is_dir: stat.file_type == FsFileType::Directory as u32,
        }
    }
}

fn cpath(path: &str) -> Result<Vec<u8>, Errno> {
    if path.as_bytes().contains(&0) {
        return Err(Errno::Inval);
    }
    let mut bytes = Vec::with_capacity(path.len() + 1);
    bytes.extend_from_slice(path.as_bytes());
    bytes.push(0);
    Ok(bytes)
}

fn errno(code: i32) -> Errno {
    match -code {
        1 => Errno::Perm,
        2 => Errno::NoEnt,
        3 => Errno::Srch,
        5 => Errno::Io,
        6 => Errno::Nxio,
        9 => Errno::BadF,
        11 => Errno::Again,
        12 => Errno::NoMem,
        13 => Errno::Access,
        14 => Errno::Fault,
        16 => Errno::Busy,
        17 => Errno::Exists,
        18 => Errno::Xdev,
        19 => Errno::NoDev,
        20 => Errno::NotDir,
        21 => Errno::IsDir,
        22 => Errno::Inval,
        23 => Errno::NFile,
        28 => Errno::NoSpc,
        30 => Errno::Rofs,
        32 => Errno::Pipe,
        34 => Errno::Range,
        38 => Errno::NoSys,
        95 => Errno::NotSupp,
        _ => Errno::Io,
    }
}

fn kind_from_u8(kind: u8) -> FileKind {
    match kind {
        1 => FileKind::Directory,
        2 | 3 => FileKind::CharDevice(crate::ramfs::DevId::Null),
        _ => FileKind::Regular,
    }
}

impl Fs for ModuleFs {
    fn lookup(&self, raw_path: &str) -> Result<Inode, Errno> {
        let path = path::normalize(raw_path)?;
        if path == "/" {
            return Ok(ROOT_INO);
        }
        self.stat_path(&path)?;
        Ok(self.ino_for(&path))
    }

    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        if buf.is_empty() {
            return Ok(0);
        }
        let path = self.path_for(ino)?;
        let handle = self.handle_for(ino, &path, O_RDONLY)?;
        let mut read = (self.ops.read)(handle, off, buf.as_mut_ptr(), buf.len());
        if read == -9 {
            // The module may have invalidated its handle (e.g. after a cached
            // write); forget it and retry once with a fresh handle.
            self.handles.borrow_mut().remove(&ino);
            self.close_handle(handle);
            let fresh = self.open_handle(&path, O_RDONLY, 0)?;
            self.handles.borrow_mut().insert(ino, fresh);
            read = (self.ops.read)(fresh, off, buf.as_mut_ptr(), buf.len());
        }
        if read < 0 {
            Err(errno(read as i32))
        } else {
            let raw = read as usize;
            let used = raw.min(buf.len());
            if raw > used {
                rkos_log::logln!("vfs: module read overran len={} used={}", buf.len(), raw);
            }
            Ok(used)
        }
    }

    fn stat(&self, ino: Inode) -> Result<FileStat, Errno> {
        let path = self.path_for(ino)?;
        let stat = self.stat_path(&path)?;
        Ok(self.file_stat(ino, stat))
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        let path = self.path_for(ino)?;
        let stat = self.stat_path(&path)?;
        Ok(kind_from_u8(stat.file_type as u8))
    }

    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        let path = self.path_for(ino)?;
        let stat = self.stat_path(&path)?;
        if stat.file_type != FsFileType::Directory as u32 {
            return Err(Errno::NotDir);
        }
        let list = self.read_dir(&path)?;
        let mut seen = BTreeSet::new();
        let mut result = Vec::new();
        for (name, kind) in list {
            if name == "." || name == ".." || !seen.insert(name.clone()) {
                continue;
            }
            let child_path = if path == "/" {
                alloc::format!("/{name}")
            } else {
                alloc::format!("{path}/{name}")
            };
            let child_ino = self.ino_for(&child_path);
            let size = self
                .stat_path(&child_path)
                .map(|stat| stat.size)
                .unwrap_or(0);
            result.push(DirEntry {
                name,
                ino: child_ino,
                kind: kind_from_u8(kind),
                size,
            });
        }
        Ok(result)
    }

    fn readdir(&self, ino: Inode, off: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let path = self.path_for(ino)?;
        let parent_ino = if path == "/" {
            ROOT_INO
        } else {
            self.lookup(path::parent(&path).unwrap_or("/"))?
        };
        let mut records = Vec::new();
        records.push(RawEntry {
            name: String::from("."),
            ino,
            kind: FileKind::Directory,
        });
        records.push(RawEntry {
            name: String::from(".."),
            ino: parent_ino,
            kind: FileKind::Directory,
        });
        for entry in self.entries(ino)? {
            records.push(RawEntry {
                name: entry.name,
                ino: entry.ino,
                kind: entry.kind,
            });
        }
        encode_dir(&records, off, out)
    }

    fn write(&self, ino: Inode, off: u64, buf: &[u8]) -> Result<usize, Errno> {
        if buf.is_empty() {
            return Ok(0);
        }
        let path = self.path_for(ino)?;
        let handle = self.handle_for(ino, &path, O_RDWR)?;
        let written = (self.ops.write)(handle, off, buf.as_ptr(), buf.len());
        if written < 0 {
            Err(errno(written as i32))
        } else {
            Ok(written as usize)
        }
    }

    fn truncate(&self, ino: Inode, size: u64) -> Result<(), Errno> {
        if size != 0 {
            return Err(Errno::NotSupp);
        }
        let path = self.path_for(ino)?;
        if let Some(handle) = self.handles.borrow_mut().remove(&ino) {
            self.close_handle(handle);
        }
        let handle = self.open_handle(&path, O_RDWR | O_TRUNC, 0)?;
        self.close_handle(handle);
        Ok(())
    }

    fn create(&self, raw_path: &str, mode: u32) -> Result<Inode, Errno> {
        let path = path::normalize(raw_path)?;
        if self.stat_path(&path).is_ok() {
            return Err(Errno::Exists);
        }
        let handle = self.open_handle(&path, O_RDWR | O_CREAT, mode)?;
        self.close_handle(handle);
        Ok(self.ino_for(&path))
    }

    fn mkdir(&self, raw_path: &str, mode: u32) -> Result<Inode, Errno> {
        let path = path::normalize(raw_path)?;
        let cpath = cpath(&path)?;
        let result = (self.ops.mkdir)(cpath.as_ptr(), mode);
        if result < 0 {
            return Err(errno(result));
        }
        Ok(self.ino_for(&path))
    }

    fn unlink(&self, raw_path: &str) -> Result<(), Errno> {
        let path = path::normalize(raw_path)?;
        let cpath = cpath(&path)?;
        let result = (self.ops.unlink)(cpath.as_ptr());
        if result < 0 {
            return Err(errno(result));
        }
        self.forget_handles();
        self.forget_prefix(&path);
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        let from = path::normalize(from)?;
        let to = path::normalize(to)?;
        let from_c = cpath(&from)?;
        let to_c = cpath(&to)?;
        let result = (self.ops.rename)(from_c.as_ptr(), to_c.as_ptr());
        if result < 0 {
            return Err(errno(result));
        }
        self.forget_handles();
        self.rename_prefix(&from, &to);
        Ok(())
    }

    fn fsync(&self, ino: Inode) -> Result<(), Errno> {
        let path = self.path_for(ino)?;
        let handle = self.open_handle(&path, O_RDONLY, 0)?;
        let result = (self.ops.fsync)(handle);
        self.close_handle(handle);
        if result < 0 {
            Err(errno(result))
        } else {
            Ok(())
        }
    }

    fn is_writable(&self) -> bool {
        true
    }
}

impl Drop for ModuleFs {
    fn drop(&mut self) {
        self.forget_handles();
    }
}

impl From<ModuleFs> for Arc<dyn Fs> {
    fn from(fs: ModuleFs) -> Self {
        Arc::new(fs)
    }
}

impl<'a> From<&'a ModuleFs> for &'a dyn Fs {
    fn from(fs: &'a ModuleFs) -> Self {
        fs
    }
}
