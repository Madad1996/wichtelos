//! Self-contained vocabulary of the FAT32 module.
//!
//! Modules must not import kernel/VFS internals, so this file mirrors only the
//! error values, inode numbers and metadata the FAT core needs. The FsOps
//! adapter translates to `rkos_module_abi::FsStat`.

use alloc::string::String;
use alloc::vec::Vec;

/// Inode number (module-local; the VFS framework maps its own handles).
pub type Inode = u64;
/// Root inode in every filesystem.
pub const ROOT_INO: Inode = 1;

pub const S_IFMT: u32 = 0o170000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;

/// linux errno values used by the FAT core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Errno {
    Perm = 1,
    NoEnt = 2,
    Io = 5,
    BadF = 9,
    NFile = 23,
    Range = 34,
    Again = 11,
    NoMem = 12,
    Access = 13,
    Fault = 14,
    Busy = 16,
    Exists = 17,
    Xdev = 18,
    NoDev = 19,
    NotDir = 20,
    IsDir = 21,
    Inval = 22,
    NoSpc = 28,
    Rofs = 30,
    Pipe = 32,
    NotSupp = 95,
}

impl Errno {
    /// Negative return value for the FsOps ABI.
    pub const fn code(self) -> i32 {
        self as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Regular,
    Directory,
}

impl FileKind {
    pub const fn type_bits(self) -> u32 {
        match self {
            FileKind::Regular => S_IFREG,
            FileKind::Directory => S_IFDIR,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileStat {
    pub size: u64,
    pub mode: u32,
    pub ino: u64,
    pub nlink: u32,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub ino: Inode,
    pub kind: FileKind,
    pub size: u64,
}

/// The FAT filesystem interface used by the module adapter and host tests.
pub trait Fs {
    fn lookup(&self, path: &str) -> Result<Inode, Errno>;
    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno>;
    fn stat(&self, ino: Inode) -> Result<FileStat, Errno>;
    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        let stat = self.stat(ino)?;
        Ok(if stat.is_dir {
            FileKind::Directory
        } else {
            FileKind::Regular
        })
    }
    /// Directory entries without `.` and `..`.
    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno>;
    fn write(&self, ino: Inode, off: u64, buf: &[u8]) -> Result<usize, Errno>;
    fn truncate(&self, ino: Inode, size: u64) -> Result<(), Errno>;
    fn create(&self, path: &str, mode: u32) -> Result<Inode, Errno>;
    fn mkdir(&self, path: &str, mode: u32) -> Result<Inode, Errno>;
    fn unlink(&self, path: &str) -> Result<(), Errno>;
    fn rename(&self, from: &str, to: &str) -> Result<(), Errno>;
    fn fsync(&self, ino: Inode) -> Result<(), Errno>;
    fn is_writable(&self) -> bool;
}
