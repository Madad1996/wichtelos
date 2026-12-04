//! In-memory filesystem and the [`Fs`] trait shared by all filesystems in
//! this crate.
//!
//! [`RamFs`] is the writable variant used for `/tmp` (and any small generated
//! tree). Its filesystem interface is read-only like every [`Fs`]; mutation
//! happens through the inherent `mkdir`/`create`/`write_file` methods, which
//! setup code and the kernel call while building the initial tree.
//!
//! Paths passed to [`Fs`] are normalised with [`crate::path::normalize`], so a
//! caller does not have to pre-clean them. All operations are panic free:
//! missing inodes become `ENOENT`, wrong node types `ENOTDIR`/`EISDIR`, and
//! malformed paths `EINVAL`.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::FileStat;

use crate::path;

/// Inode number. Inode numbers are stable while the filesystem exists and are
/// only meaningful together with the [`Fs`] that produced them.
pub type Inode = u64;

/// Inode number of the root directory in every filesystem of this crate.
pub const ROOT_INO: Inode = 1;

/// `st_mode` file type mask and values (Linux values).
pub const S_IFMT: u32 = 0o170000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFSOCK: u32 = 0o140000;

/// `d_type` values for `getdents64`.
pub const DT_UNKNOWN: u8 = 0;
pub const DT_FIFO: u8 = 1;
pub const DT_CHR: u8 = 2;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;

/// Largest file [`RamFs`] accepts (16 MiB), a defensive limit for the kernel
/// heap.
pub const MAX_FILE_SIZE: usize = 16 * 1024 * 1024;

/// Which device a character-special node is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevId {
    /// `/dev/null`: reads return EOF, writes are discarded.
    Null,
    /// `/dev/console` and `/dev/tty`: reads/writes go to the [`crate::tty::Tty`].
    Console,
    /// `/dev/fb0`: framebuffer info, `mmap` window and RKIO ioctls.
    Framebuffer,
    /// `/dev/input0`: raw input records.
    Input,
    /// `/dev/rtc`: current UTC time.
    Rtc,
    /// `/dev/kmsg`: kernel log ring as text lines.
    Kmsg,
}

/// The kind of a filesystem node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Regular,
    Directory,
    CharDevice(DevId),
}

impl FileKind {
    /// `d_type` of this kind for `getdents64`.
    pub const fn d_type(self) -> u8 {
        match self {
            FileKind::Regular => DT_REG,
            FileKind::Directory => DT_DIR,
            FileKind::CharDevice(_) => DT_CHR,
        }
    }

    /// The `S_IF*` bits for `st_mode`.
    pub const fn type_bits(self) -> u32 {
        match self {
            FileKind::Regular => S_IFREG,
            FileKind::Directory => S_IFDIR,
            FileKind::CharDevice(_) => S_IFCHR,
        }
    }
}

/// One entry returned by [`RamFs::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub ino: Inode,
    pub kind: FileKind,
    pub size: u64,
}

/// A filesystem as seen by the VFS.
///
/// The first group of methods is mandatory. The write operations default to
/// `EROFS`, so a read-only filesystem only has to implement lookup/read/
/// readdir/stat. `lookup` takes a normalised or unnormalised path (relative
/// paths are resolved against the filesystem root).
pub trait Fs {
    /// Resolve `path` to an inode.
    fn lookup(&self, path: &str) -> Result<Inode, Errno>;

    /// Read at most `buf.len()` bytes at byte offset `off` from a regular file.
    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno>;

    /// Fill `out` with `linux_dirent64` records starting at entry index `off`.
    ///
    /// `off` is an opaque directory cursor: entry `off` (counting `.` and
    /// `..`) is the first one written. Each record's `d_off` field contains the
    /// cursor for the next call. Returns the number of bytes written (zero at
    /// end of directory) or [`Errno::Inval`] when `out` cannot hold even the
    /// first record.
    fn readdir(&self, ino: Inode, off: u64, out: &mut [u8]) -> Result<usize, Errno>;

    /// Metadata of `ino`.
    fn stat(&self, ino: Inode) -> Result<FileStat, Errno>;

    /// Kind of `ino`; derived from [`Fs::stat`] unless a filesystem has
    /// special nodes (like devfs).
    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        let stat = self.stat(ino)?;
        Ok(if stat.is_dir {
            FileKind::Directory
        } else {
            FileKind::Regular
        })
    }

    /// Inode of the filesystem root.
    fn root(&self) -> Inode {
        ROOT_INO
    }

    /// Directory entries of `ino`, excluding `.` and `..`.
    ///
    /// Filesystems may override this for efficiency; the default walks
    /// [`Fs::readdir`] in 4 KiB chunks. `size` is zero unless the
    /// implementation fills it in (callers use [`Fs::stat`] when they need it).
    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        let mut result = Vec::new();
        let mut buffer = alloc::vec![0u8; 4096];
        let mut offset = 0u64;
        loop {
            let written = self.readdir(ino, offset, &mut buffer)?;
            if written == 0 {
                break;
            }
            let (records, next) = decode_dirents(&buffer[..written])?;
            for (record_ino, name) in records {
                if name == "." || name == ".." {
                    continue;
                }
                let kind = self.kind(record_ino)?;
                result.push(DirEntry {
                    name,
                    ino: record_ino,
                    kind,
                    size: 0,
                });
            }
            match next {
                Some(cursor) => offset = cursor,
                None => break,
            }
            if result.len() > 100_000 {
                break; // defensive cap for a corrupt directory
            }
        }
        Ok(result)
    }

    /// Write `buf` at byte offset `off`; extends the file as needed.
    fn write(&self, _ino: Inode, _off: u64, _buf: &[u8]) -> Result<usize, Errno> {
        Err(Errno::Rofs)
    }

    /// Resize a regular file to `size` bytes.
    fn truncate(&self, _ino: Inode, _size: u64) -> Result<(), Errno> {
        Err(Errno::Rofs)
    }

    /// Create a regular file at `path` (parent must exist).
    fn create(&self, _path: &str, _mode: u32) -> Result<Inode, Errno> {
        Err(Errno::Rofs)
    }

    /// Create a directory at `path` (parent must exist).
    fn mkdir(&self, _path: &str, _mode: u32) -> Result<Inode, Errno> {
        Err(Errno::Rofs)
    }

    /// Remove a file or an empty directory at `path`.
    fn unlink(&self, _path: &str) -> Result<(), Errno> {
        Err(Errno::Rofs)
    }

    /// Move/rename `from` to `to` inside this filesystem.
    fn rename(&self, _from: &str, _to: &str) -> Result<(), Errno> {
        Err(Errno::Rofs)
    }

    /// Flush filesystem buffers (no-op for pure RAM filesystems).
    fn fsync(&self, _ino: Inode) -> Result<(), Errno> {
        Ok(())
    }

    /// `true` when the filesystem accepts writes.
    fn is_writable(&self) -> bool {
        false
    }
}

/// Decode `linux_dirent64` records; returns their names/inodes and the last
/// `d_off` cursor. Used by the default [`Fs::entries`] implementation.
#[allow(clippy::type_complexity)]
pub(crate) fn decode_dirents(buf: &[u8]) -> Result<(Vec<(Inode, String)>, Option<u64>), Errno> {
    let mut records = Vec::new();
    let mut at = 0usize;
    let mut last = None;
    while at + DIRENT_HEADER <= buf.len() {
        let record_len = u16::from_le_bytes([buf[at + 16], buf[at + 17]]) as usize;
        if record_len < DIRENT_HEADER + 1 || at + record_len > buf.len() {
            return Err(Errno::Inval);
        }
        let ino = u64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
        last = Some(u64::from_le_bytes(buf[at + 8..at + 16].try_into().unwrap()));
        let name_bytes = &buf[at + DIRENT_HEADER..at + record_len];
        let end = name_bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(name_bytes.len());
        let name = core::str::from_utf8(&name_bytes[..end]).map_err(|_| Errno::Inval)?;
        records.push((ino, String::from(name)));
        at += record_len;
    }
    Ok((records, last))
}

// ---------------------------------------------------------------------------
// linux_dirent64 encoding (shared with pkgfs and devfs)
// ---------------------------------------------------------------------------

/// On-disk layout: `u64 d_ino; i64 d_off; u16 d_reclen; u8 d_type; char name[]`.
const DIRENT_HEADER: usize = 8 + 8 + 2 + 1;

pub(crate) struct RawEntry {
    pub name: String,
    pub ino: Inode,
    pub kind: FileKind,
}

fn dirent_len(name_len: usize) -> usize {
    (DIRENT_HEADER + name_len + 1 + 7) & !7
}

fn put_u64(out: &mut [u8], at: usize, value: u64) {
    out[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn put_u16(out: &mut [u8], at: usize, value: u16) {
    out[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_dirent(out: &mut [u8], at: usize, offset: u64, entry: &RawEntry) {
    let record_len = dirent_len(entry.name.len());
    let slot = &mut out[at..at + record_len];
    slot.fill(0);
    put_u64(slot, 0, entry.ino);
    // `d_off` is the cursor for the *next* record.
    put_u64(slot, 8, offset + 1);
    put_u16(slot, 16, record_len as u16);
    slot[18] = entry.kind.d_type();
    slot[DIRENT_HEADER..DIRENT_HEADER + entry.name.len()].copy_from_slice(entry.name.as_bytes());
}

/// Encode `entries` as `linux_dirent64` records starting at index `off`.
pub(crate) fn encode_dir(entries: &[RawEntry], off: u64, out: &mut [u8]) -> Result<usize, Errno> {
    let start = usize::try_from(off).map_err(|_| Errno::Inval)?;
    if start >= entries.len() {
        return Ok(0);
    }
    let mut written = 0usize;
    for (index, entry) in entries.iter().enumerate().skip(start) {
        let needed = dirent_len(entry.name.len());
        if written + needed > out.len() {
            if written == 0 {
                return Err(Errno::Inval);
            }
            break;
        }
        put_dirent(out, written, index as u64, entry);
        written += needed;
    }
    Ok(written)
}

/// Cursor stored in the final record of a previously filled buffer.
pub(crate) fn last_dirent_off(buf: &[u8], written: usize) -> Option<u64> {
    let mut at = 0usize;
    let mut last = None;
    while at + DIRENT_HEADER <= written {
        let record_len = u16::from_le_bytes([buf[at + 16], buf[at + 17]]) as usize;
        if record_len < DIRENT_HEADER + 1 || at + record_len > written {
            return None;
        }
        last = Some(u64::from_le_bytes([
            buf[at + 8],
            buf[at + 9],
            buf[at + 10],
            buf[at + 11],
            buf[at + 12],
            buf[at + 13],
            buf[at + 14],
            buf[at + 15],
        ]));
        at += record_len;
    }
    last
}

// ---------------------------------------------------------------------------
// RamFs
// ---------------------------------------------------------------------------

struct Node {
    kind: FileKind,
    /// Permission bits (without the `S_IF*` type bits).
    mode: u32,
    data: Vec<u8>,
    children: BTreeMap<String, Inode>,
    parent: Inode,
    nlink: u32,
}

impl Node {
    fn dir(parent: Inode, mode: u32) -> Self {
        Self {
            kind: FileKind::Directory,
            mode,
            data: Vec::new(),
            children: BTreeMap::new(),
            parent,
            nlink: 2,
        }
    }

    fn file(mode: u32, parent: Inode) -> Self {
        Self {
            kind: FileKind::Regular,
            mode,
            data: Vec::new(),
            children: BTreeMap::new(),
            parent,
            nlink: 1,
        }
    }
}

/// Writable in-memory filesystem (tmpfs/ramfs).
///
/// A fresh instance contains only the root directory; [`RamFs::mkdir`],
/// [`RamFs::create`] and [`RamFs::write_file`] build the tree.
pub struct RamFs {
    nodes: BTreeMap<Inode, Node>,
    next_ino: Inode,
}

impl Default for RamFs {
    fn default() -> Self {
        Self::new()
    }
}

impl RamFs {
    /// Create a filesystem with an empty root directory.
    pub fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(ROOT_INO, Node::dir(ROOT_INO, 0o755));
        Self {
            nodes,
            next_ino: ROOT_INO + 1,
        }
    }

    fn alloc_ino(&mut self) -> Inode {
        let ino = self.next_ino;
        self.next_ino = self.next_ino.wrapping_add(1);
        // 0 is not a valid inode; skipping it keeps `ROOT_INO` semantics.
        if self.next_ino == 0 {
            self.next_ino = 1;
        }
        ino
    }

    fn node(&self, ino: Inode) -> Result<&Node, Errno> {
        self.nodes.get(&ino).ok_or(Errno::NoEnt)
    }

    fn node_mut(&mut self, ino: Inode) -> Result<&mut Node, Errno> {
        self.nodes.get_mut(&ino).ok_or(Errno::NoEnt)
    }

    /// Resolve a path to an inode by walking from the root.
    fn walk(&self, path: &str) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Ok(ROOT_INO);
        }
        let mut ino = ROOT_INO;
        for component in path[1..].split('/') {
            let node = self.node(ino)?;
            if node.kind != FileKind::Directory {
                return Err(Errno::NotDir);
            }
            ino = *node.children.get(component).ok_or(Errno::NoEnt)?;
        }
        Ok(ino)
    }

    /// Resolve `path` and return its inode (helper around [`Fs::lookup`]).
    pub fn lookup_ino(&self, path: &str) -> Result<Inode, Errno> {
        self.walk(path)
    }

    /// Raw contents of a regular file.
    pub fn file_data(&self, ino: Inode) -> Result<&[u8], Errno> {
        let node = self.node(ino)?;
        match node.kind {
            FileKind::Regular => Ok(&node.data),
            FileKind::Directory => Err(Errno::IsDir),
            FileKind::CharDevice(_) => Err(Errno::Inval),
        }
    }

    /// List the direct children of a directory, sorted by name.
    pub fn list(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        let node = self.node(ino)?;
        if node.kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        let mut entries = Vec::with_capacity(node.children.len());
        for (name, &child_ino) in &node.children {
            let child = self.node(child_ino)?;
            entries.push(DirEntry {
                name: name.clone(),
                ino: child_ino,
                kind: child.kind,
                size: if child.kind == FileKind::Regular {
                    child.data.len() as u64
                } else {
                    0
                },
            });
        }
        Ok(entries)
    }

    fn check_parent(&self, path: &str) -> Result<(Inode, String), Errno> {
        let parent_path = path::parent(path).ok_or(Errno::Inval)?;
        let parent = self.walk(parent_path)?;
        let node = self.node(parent)?;
        if node.kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        let name = path::file_name(path).ok_or(Errno::Inval)?;
        Ok((parent, name.to_string()))
    }

    fn new_child(&mut self, parent: Inode, name: String, node: Node) -> Inode {
        let ino = self.alloc_ino();
        if node.kind == FileKind::Directory {
            if let Some(parent_node) = self.nodes.get_mut(&parent) {
                parent_node.nlink = parent_node.nlink.saturating_add(1);
            }
        }
        if let Some(parent_node) = self.nodes.get_mut(&parent) {
            parent_node.children.insert(name, ino);
        }
        self.nodes.insert(ino, node);
        ino
    }

    /// Create a directory. Fails with `EEXIST` when the path exists.
    pub fn make_dir(&mut self, path: &str, mode: u32) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Err(Errno::Exists);
        }
        let (parent, name) = self.check_parent(&path)?;
        if self.node(parent)?.children.contains_key(&name) {
            return Err(Errno::Exists);
        }
        Ok(self.new_child(parent, name, Node::dir(parent, mode & 0o7777)))
    }

    /// Create an empty regular file. Fails with `EEXIST` when it exists.
    pub fn make_file(&mut self, path: &str, mode: u32) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Err(Errno::Exists);
        }
        let (parent, name) = self.check_parent(&path)?;
        if self.node(parent)?.children.contains_key(&name) {
            return Err(Errno::Exists);
        }
        Ok(self.new_child(parent, name, Node::file(mode & 0o7777, parent)))
    }

    /// Create or truncate `path` and fill it with `data`.
    pub fn put_file(&mut self, path: &str, data: &[u8]) -> Result<Inode, Errno> {
        if data.len() > MAX_FILE_SIZE {
            return Err(Errno::NoSpc);
        }
        let path = path::normalize(path)?;
        match self.walk(&path) {
            Ok(ino) => {
                let node = self.node_mut(ino)?;
                match node.kind {
                    FileKind::Regular => {
                        node.data.clear();
                        node.data.extend_from_slice(data);
                        Ok(ino)
                    }
                    FileKind::Directory => Err(Errno::IsDir),
                    FileKind::CharDevice(_) => Err(Errno::Inval),
                }
            }
            Err(Errno::NoEnt) => {
                let ino = self.make_file(&path, 0o644)?;
                self.write_at(ino, 0, data)?;
                Ok(ino)
            }
            Err(error) => Err(error),
        }
    }

    /// Write at a byte offset, zero-filling gaps; extends the file if needed.
    pub fn write_at(&mut self, ino: Inode, off: u64, data: &[u8]) -> Result<usize, Errno> {
        let off = usize::try_from(off).map_err(|_| Errno::Inval)?;
        let node = self.node_mut(ino)?;
        if node.kind != FileKind::Regular {
            return Err(Errno::IsDir);
        }
        let end = off.checked_add(data.len()).ok_or(Errno::Inval)?;
        if end > MAX_FILE_SIZE {
            return Err(Errno::NoSpc);
        }
        if node.data.len() < end {
            node.data.resize(end, 0);
        }
        node.data[off..end].copy_from_slice(data);
        Ok(data.len())
    }

    /// Append to a regular file (creating it when missing).
    pub fn append_file(&mut self, path: &str, data: &[u8]) -> Result<usize, Errno> {
        let ino = match self.walk(path) {
            Ok(ino) => ino,
            Err(Errno::NoEnt) => self.make_file(path, 0o644)?,
            Err(error) => return Err(error),
        };
        let offset = self.file_data(ino)?.len() as u64;
        self.write_at(ino, offset, data)
    }

    /// Remove a regular file.
    pub fn remove_file(&mut self, path: &str) -> Result<(), Errno> {
        let path = path::normalize(path)?;
        let (parent, name) = self.check_parent(&path)?;
        let ino = *self.node(parent)?.children.get(&name).ok_or(Errno::NoEnt)?;
        if self.node(ino)?.kind == FileKind::Directory {
            return Err(Errno::IsDir);
        }
        if let Some(parent_node) = self.nodes.get_mut(&parent) {
            parent_node.children.remove(&name);
        }
        self.nodes.remove(&ino);
        Ok(())
    }

    /// Remove an empty directory.
    pub fn remove_dir(&mut self, path: &str) -> Result<(), Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Err(Errno::Inval);
        }
        let (parent, name) = self.check_parent(&path)?;
        let ino = *self.node(parent)?.children.get(&name).ok_or(Errno::NoEnt)?;
        let node = self.node(ino)?;
        if node.kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        if !node.children.is_empty() {
            return Err(Errno::Busy);
        }
        if let Some(parent_node) = self.nodes.get_mut(&parent) {
            parent_node.children.remove(&name);
            parent_node.nlink = parent_node.nlink.saturating_sub(1);
        }
        self.nodes.remove(&ino);
        Ok(())
    }

    /// Resize a regular file, zero-filling new space.
    pub fn set_size(&mut self, ino: Inode, size: u64) -> Result<(), Errno> {
        let size = usize::try_from(size).map_err(|_| Errno::Inval)?;
        if size > MAX_FILE_SIZE {
            return Err(Errno::NoSpc);
        }
        let node = self.node_mut(ino)?;
        if node.kind != FileKind::Regular {
            return Err(Errno::IsDir);
        }
        node.data.resize(size, 0);
        Ok(())
    }

    /// Rename/move a node inside this filesystem.
    pub fn move_path(&mut self, from: &str, to: &str) -> Result<(), Errno> {
        let from = path::normalize(from)?;
        let to = path::normalize(to)?;
        if from == to {
            return Ok(());
        }
        if from == "/" || to == "/" {
            return Err(Errno::Inval);
        }
        let from_ino = self.walk(&from)?;
        let (from_parent, from_name) = self.check_parent(&from)?;
        let (to_parent, to_name) = self.check_parent(&to)?;

        let from_is_dir = self.node(from_ino)?.kind == FileKind::Directory;
        let to_is_dir = self.node(to_parent)?.kind == FileKind::Directory;
        if !to_is_dir {
            return Err(Errno::NotDir);
        }
        // Moving a directory into itself (or below itself) is invalid.
        if from_is_dir && (to_parent == from_ino || to.starts_with(&alloc::format!("{from}/"))) {
            return Err(Errno::Inval);
        }

        let existing = self.node(to_parent)?.children.get(&to_name).copied();
        if let Some(dest_ino) = existing {
            if dest_ino == from_ino {
                return Ok(());
            }
            let dest_is_dir = self.node(dest_ino)?.kind == FileKind::Directory;
            if dest_is_dir {
                let empty = self.node(dest_ino)?.children.is_empty();
                if !empty || !from_is_dir {
                    return Err(Errno::Exists);
                }
                self.remove_dir(&to)?;
            } else {
                self.remove_file(&to)?;
            }
        }

        {
            let parent = self.node_mut(from_parent)?;
            parent.children.remove(&from_name);
        }
        {
            let parent = self.node_mut(to_parent)?;
            parent.children.insert(to_name, from_ino);
        }
        self.node_mut(from_ino)?.parent = to_parent;
        if from_is_dir && from_parent != to_parent {
            if let Some(parent) = self.nodes.get_mut(&from_parent) {
                parent.nlink = parent.nlink.saturating_sub(1);
            }
            if let Some(parent) = self.nodes.get_mut(&to_parent) {
                parent.nlink = parent.nlink.saturating_add(1);
            }
        }
        Ok(())
    }

    /// Number of nodes, including the root.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
}

impl<'b> From<&'b RamFs> for &'b dyn Fs {
    fn from(fs: &'b RamFs) -> Self {
        fs
    }
}

impl From<RamFs> for Arc<dyn Fs> {
    fn from(fs: RamFs) -> Self {
        Arc::new(fs)
    }
}

impl Fs for RamFs {
    fn lookup(&self, path: &str) -> Result<Inode, Errno> {
        self.walk(path)
    }

    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let node = self.node(ino)?;
        match node.kind {
            FileKind::Regular => {}
            FileKind::Directory => return Err(Errno::IsDir),
            FileKind::CharDevice(_) => return Err(Errno::Inval),
        }
        let off = usize::try_from(off).map_err(|_| Errno::Inval)?;
        if off >= node.data.len() {
            return Ok(0);
        }
        let count = buf.len().min(node.data.len() - off);
        buf[..count].copy_from_slice(&node.data[off..off + count]);
        Ok(count)
    }

    fn readdir(&self, ino: Inode, off: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let node = self.node(ino)?;
        if node.kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        let mut entries = Vec::with_capacity(node.children.len() + 2);
        entries.push(RawEntry {
            name: String::from("."),
            ino,
            kind: FileKind::Directory,
        });
        entries.push(RawEntry {
            name: String::from(".."),
            ino: node.parent,
            kind: FileKind::Directory,
        });
        for (name, &child_ino) in &node.children {
            let child = self.node(child_ino)?;
            entries.push(RawEntry {
                name: name.clone(),
                ino: child_ino,
                kind: child.kind,
            });
        }
        encode_dir(&entries, off, out)
    }

    fn stat(&self, ino: Inode) -> Result<FileStat, Errno> {
        let node = self.node(ino)?;
        Ok(FileStat {
            size: if node.kind == FileKind::Regular {
                node.data.len() as u64
            } else {
                0
            },
            mode: node.kind.type_bits() | (node.mode & 0o7777),
            ino,
            nlink: node.nlink,
            is_dir: node.kind == FileKind::Directory,
        })
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        Ok(self.node(ino)?.kind)
    }

    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        self.list(ino)
    }
}
