//! Robust in-memory filesystem (RAMFS) for rkos.
//!
//! Paths are always normalised to absolute form before they touch the node
//! table: repeated slashes collapse, `.` components vanish and `..` never
//! climbs above `/`. There is no trailing slash except for the root itself.
//! Relative paths are interpreted relative to `/` unless a caller uses
//! [`RamFs::resolve`] with an explicit working directory.
//!
//! Limits (see [`MAX_FILE_SIZE`] and [`MAX_ENTRIES`]) keep the filesystem
//! small enough for the UEFI pool; all failures are reported as [`FsError`].

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Maximum size of a single file in bytes (64 KiB).
pub const MAX_FILE_SIZE: usize = 64 * 1024;

/// Maximum number of entries (files and directories) below the root.
pub const MAX_ENTRIES: usize = 256;

/// One filesystem node.
#[derive(Debug, Clone, Default)]
pub struct Inode {
    /// File contents (always empty for directories).
    pub content: Vec<u8>,
    /// Whether this node is a directory.
    pub is_dir: bool,
    /// Stable inode number, unique for the lifetime of the filesystem.
    pub inode: u64,
    /// Last modification tick (see [`RamFs::tick`]).
    pub mtime: u64,
}

/// Metadata of one node, as returned by [`RamFs::metadata`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    /// Stable inode number.
    pub inode: u64,
    /// File size in bytes; zero for directories.
    pub size: u64,
    /// Whether the node is a directory.
    pub is_dir: bool,
    /// Last modification tick.
    pub mtime: u64,
}

/// One entry returned by [`RamFs::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// Entry name (no slashes).
    pub name: String,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// File size in bytes; zero for directories.
    pub size: u64,
    /// Stable inode number.
    pub inode: u64,
}

/// Errors reported by filesystem operations.
#[derive(Debug, PartialEq, Eq)]
pub enum FsError {
    /// The path does not exist.
    NotFound,
    /// The path already exists (and was not expected to).
    Exists,
    /// A path component (or the directory to operate in) is not a directory.
    NotADirectory,
    /// The path denotes a directory, but a file operation was requested.
    IsADirectory,
    /// The root directory cannot be removed or renamed.
    IsRoot,
    /// A filesystem limit (file size or entry count) would be exceeded.
    NoSpace,
    /// The path is empty or otherwise malformed.
    InvalidPath,
}

impl FsError {
    /// Short, ASCII-only German description used by the shell commands.
    pub fn as_str(&self) -> &'static str {
        match self {
            FsError::NotFound => "nicht gefunden",
            FsError::Exists => "existiert bereits",
            FsError::NotADirectory => "kein Verzeichnis",
            FsError::IsADirectory => "ist ein Verzeichnis",
            FsError::IsRoot => "Wurzelverzeichnis ist geschuetzt",
            FsError::NoSpace => "kein Platz",
            FsError::InvalidPath => "ungueltiger Pfad",
        }
    }
}

impl core::fmt::Display for FsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// In-memory filesystem with directories, files and metadata.
#[derive(Clone, Debug)]
pub struct RamFs {
    nodes: BTreeMap<String, Inode>,
    next_inode: u64,
    clock: u64,
}

impl Default for RamFs {
    fn default() -> Self {
        Self::new()
    }
}

impl RamFs {
    /// Create a filesystem containing `/`, `/home`, `/tmp` and `/bin`.
    pub fn new() -> Self {
        let mut fs = Self {
            nodes: BTreeMap::new(),
            next_inode: 1,
            clock: 0,
        };
        fs.insert_new_dir("/", 1);
        fs.insert_new_dir("/home", 1);
        fs.insert_new_dir("/tmp", 1);
        fs.insert_new_dir("/bin", 1);
        fs
    }

    fn insert_new_dir(&mut self, path: &str, mtime: u64) {
        let inode = self.alloc_inode();
        self.nodes.insert(
            String::from(path),
            Inode {
                content: Vec::new(),
                is_dir: true,
                inode,
                mtime,
            },
        );
    }

    fn alloc_inode(&mut self) -> u64 {
        let inode = self.next_inode;
        self.next_inode = self.next_inode.wrapping_add(1).max(1);
        inode
    }

    /// Current logical clock. Every mutation advances it by at least one and
    /// stores the new value as `mtime`, so timestamps are strictly increasing.
    pub fn tick(&self) -> u64 {
        self.clock
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        if self.clock == 0 {
            self.clock = 1;
        }
        self.clock
    }

    // ------------------------------------------------------------------
    // Path handling
    // ------------------------------------------------------------------

    /// Normalise `path` against `cwd` and return an absolute path with no
    /// trailing slash (except `/`). Paths starting with `/` ignore `cwd`.
    pub fn resolve(&self, path: &str, cwd: &str) -> String {
        let cwd = if cwd.is_empty() || !cwd.starts_with('/') {
            "/"
        } else {
            cwd
        };
        let path = if path.is_empty() { cwd } else { path };
        Self::normalize(path, cwd)
    }

    /// Normalise an absolute-or-relative path against `/`, rejecting empty and
    /// NUL-containing paths.
    fn normalize_checked(path: &str) -> Result<String, FsError> {
        if path.is_empty() || path.as_bytes().contains(&0) {
            return Err(FsError::InvalidPath);
        }
        Ok(Self::normalize(path, "/"))
    }

    fn normalize(path: &str, cwd: &str) -> String {
        let base = if path.starts_with('/') { "/" } else { cwd };
        let mut comps: Vec<&str> = Vec::new();
        for part in base.split('/').chain(path.split('/')) {
            match part {
                "" | "." => {}
                ".." => {
                    // Clamping at the root: ".." above "/" stays at "/".
                    comps.pop();
                }
                other => comps.push(other),
            }
        }
        if comps.is_empty() {
            return String::from("/");
        }
        let mut out = String::new();
        for comp in comps {
            out.push('/');
            out.push_str(comp);
        }
        out
    }

    /// Parent directory of an already normalised path, `None` for the root.
    fn parent_of(path: &str) -> Option<String> {
        if path == "/" {
            return None;
        }
        match path.rfind('/') {
            Some(0) => Some(String::from("/")),
            Some(i) => Some(String::from(&path[..i])),
            None => None,
        }
    }

    fn dir_of_node(nodes: &BTreeMap<String, Inode>, path: &str) -> Result<(), FsError> {
        match nodes.get(path) {
            Some(node) if node.is_dir => Ok(()),
            Some(_) => Err(FsError::NotADirectory),
            None => Err(FsError::NotFound),
        }
    }

    /// Check that the parent of `path` exists and is a directory.
    fn check_parent(&self, path: &str) -> Result<(), FsError> {
        match Self::parent_of(path) {
            Some(parent) => Self::dir_of_node(&self.nodes, &parent),
            None => Err(FsError::InvalidPath),
        }
    }

    fn ensure_capacity(&self) -> Result<(), FsError> {
        if self.entries() >= MAX_ENTRIES {
            Err(FsError::NoSpace)
        } else {
            Ok(())
        }
    }

    /// Number of entries below the root (files and directories).
    pub fn entries(&self) -> usize {
        self.nodes.len().saturating_sub(1)
    }

    /// Number of regular files.
    pub fn files(&self) -> usize {
        self.nodes.values().filter(|n| !n.is_dir).count()
    }

    /// Number of directories (including the root).
    pub fn dirs(&self) -> usize {
        self.nodes.values().filter(|n| n.is_dir).count()
    }

    /// Sum of all file sizes in bytes.
    pub fn used_bytes(&self) -> u64 {
        self.nodes
            .values()
            .filter(|n| !n.is_dir)
            .map(|n| n.content.len() as u64)
            .sum()
    }

    /// Maximum number of entries below the root.
    pub fn capacity(&self) -> usize {
        MAX_ENTRIES
    }

    // ------------------------------------------------------------------
    // Queries
    // ------------------------------------------------------------------

    /// Whether `path` exists.
    pub fn exists(&self, path: &str) -> bool {
        match Self::normalize_checked(path) {
            Ok(path) => self.nodes.contains_key(&path),
            Err(_) => false,
        }
    }

    /// Whether `path` exists and is a directory.
    pub fn is_dir(&self, path: &str) -> bool {
        match Self::normalize_checked(path) {
            Ok(path) => self.nodes.get(&path).map_or(false, |n| n.is_dir),
            Err(_) => false,
        }
    }

    /// Whether `path` exists and is a regular file.
    pub fn is_file(&self, path: &str) -> bool {
        match Self::normalize_checked(path) {
            Ok(path) => self.nodes.get(&path).map_or(false, |n| !n.is_dir),
            Err(_) => false,
        }
    }

    /// List the children of `dir`, sorted by name. Returns an empty vector if
    /// `dir` does not exist or is not a directory.
    pub fn list(&self, dir: &str) -> Vec<DirEntry> {
        let dir = match Self::normalize_checked(dir) {
            Ok(dir) => dir,
            Err(_) => return Vec::new(),
        };
        if !self.nodes.get(&dir).map_or(false, |n| n.is_dir) {
            return Vec::new();
        }
        let prefix = if dir == "/" {
            String::from("/")
        } else {
            format!("{dir}/")
        };
        let mut out = Vec::new();
        for (path, node) in self.nodes.iter() {
            let name = match path.strip_prefix(&prefix) {
                Some(name) if !name.is_empty() && !name.contains('/') => name,
                _ => continue,
            };
            out.push(DirEntry {
                name: String::from(name),
                is_dir: node.is_dir,
                size: if node.is_dir {
                    0
                } else {
                    node.content.len() as u64
                },
                inode: node.inode,
            });
        }
        out
    }

    /// Read the contents of a regular file. Returns `None` for directories and
    /// missing paths.
    pub fn read(&self, path: &str) -> Option<&[u8]> {
        let path = Self::normalize_checked(path).ok()?;
        self.nodes
            .get(&path)
            .filter(|n| !n.is_dir)
            .map(|n| n.content.as_slice())
    }

    /// Metadata of `path`, or `None` if it does not exist.
    pub fn metadata(&self, path: &str) -> Option<Metadata> {
        let path = Self::normalize_checked(path).ok()?;
        let node = self.nodes.get(&path)?;
        Some(Metadata {
            inode: node.inode,
            size: if node.is_dir {
                0
            } else {
                node.content.len() as u64
            },
            is_dir: node.is_dir,
            mtime: node.mtime,
        })
    }

    /// Size of a file in bytes, or of a directory (always `0`).
    pub fn size(&self, path: &str) -> Option<u64> {
        self.metadata(path).map(|m| m.size)
    }

    // ------------------------------------------------------------------
    // Mutations
    // ------------------------------------------------------------------

    /// Create or replace the regular file `path`.
    pub fn write(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        let path = Self::normalize_checked(path)?;
        if data.len() > MAX_FILE_SIZE {
            return Err(FsError::NoSpace);
        }
        match self.nodes.get(&path) {
            Some(node) if node.is_dir => return Err(FsError::IsADirectory),
            Some(_) => {
                let now = self.next_tick();
                if let Some(node) = self.nodes.get_mut(&path) {
                    node.content.clear();
                    node.content.extend_from_slice(data);
                    node.mtime = now;
                }
                Ok(())
            }
            None => {
                self.check_parent(&path)?;
                self.ensure_capacity()?;
                let inode = self.alloc_inode();
                let now = self.next_tick();
                self.nodes.insert(
                    path,
                    Inode {
                        content: data.to_vec(),
                        is_dir: false,
                        inode,
                        mtime: now,
                    },
                );
                Ok(())
            }
        }
    }

    /// Append `data` to a file, creating it if it does not exist.
    pub fn append(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        let path = Self::normalize_checked(path)?;
        match self.nodes.get(&path) {
            Some(node) if node.is_dir => Err(FsError::IsADirectory),
            Some(node) => {
                if node.content.len().saturating_add(data.len()) > MAX_FILE_SIZE {
                    return Err(FsError::NoSpace);
                }
                let now = self.next_tick();
                if let Some(node) = self.nodes.get_mut(&path) {
                    node.content.extend_from_slice(data);
                    node.mtime = now;
                }
                Ok(())
            }
            None => {
                if data.len() > MAX_FILE_SIZE {
                    return Err(FsError::NoSpace);
                }
                self.check_parent(&path)?;
                self.ensure_capacity()?;
                let inode = self.alloc_inode();
                let now = self.next_tick();
                self.nodes.insert(
                    path,
                    Inode {
                        content: data.to_vec(),
                        is_dir: false,
                        inode,
                        mtime: now,
                    },
                );
                Ok(())
            }
        }
    }

    /// Create a file (empty) or refresh its modification time.
    pub fn touch(&mut self, path: &str) -> Result<(), FsError> {
        let path = Self::normalize_checked(path)?;
        match self.nodes.get(&path).map(|n| n.is_dir) {
            Some(true) => Err(FsError::IsADirectory),
            Some(false) => {
                let now = self.next_tick();
                if let Some(node) = self.nodes.get_mut(&path) {
                    node.mtime = now;
                }
                Ok(())
            }
            None => self.write(&path, &[]),
        }
    }

    /// Create the directory `path`; the parent must already exist.
    pub fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        let path = Self::normalize_checked(path)?;
        if path == "/" || self.nodes.contains_key(&path) {
            return Err(FsError::Exists);
        }
        self.check_parent(&path)?;
        self.ensure_capacity()?;
        let inode = self.alloc_inode();
        let now = self.next_tick();
        self.nodes.insert(
            path,
            Inode {
                content: Vec::new(),
                is_dir: true,
                inode,
                mtime: now,
            },
        );
        Ok(())
    }

    /// Remove a file, or a directory together with all of its children.
    ///
    /// The root cannot be removed. Shell `rm` without `-r` refuses directories
    /// before calling this method.
    pub fn remove(&mut self, path: &str) -> Result<(), FsError> {
        let path = Self::normalize_checked(path)?;
        if path == "/" {
            return Err(FsError::IsRoot);
        }
        let node = match self.nodes.get(&path) {
            Some(node) => node,
            None => return Err(FsError::NotFound),
        };
        let is_dir = node.is_dir;
        let now = self.next_tick();
        if is_dir {
            let prefix = format!("{path}/");
            let children: Vec<String> = self
                .nodes
                .keys()
                .filter(|key| key.starts_with(&prefix))
                .cloned()
                .collect();
            for child in children {
                self.nodes.remove(&child);
            }
        }
        self.nodes.remove(&path);
        if let Some(parent) = Self::parent_of(&path) {
            if let Some(parent) = self.nodes.get_mut(&parent) {
                parent.mtime = now;
            }
        }
        Ok(())
    }

    /// Rename or move `from` to `to`. Both paths must have existing parent
    /// directories and `to` must not exist yet.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        let src = Self::normalize_checked(from)?;
        let dst = Self::normalize_checked(to)?;
        if src == "/" || dst == "/" {
            return Err(FsError::IsRoot);
        }
        if src == dst {
            return Err(FsError::InvalidPath);
        }
        let is_dir = match self.nodes.get(&src) {
            Some(node) => node.is_dir,
            None => return Err(FsError::NotFound),
        };
        if self.nodes.contains_key(&dst) {
            return Err(FsError::Exists);
        }
        self.check_parent(&dst)?;
        let prefix = format!("{src}/");
        if is_dir && dst.starts_with(&prefix) {
            return Err(FsError::InvalidPath);
        }
        let now = self.next_tick();
        if is_dir {
            let children: Vec<String> = self
                .nodes
                .keys()
                .filter(|key| key.starts_with(&prefix))
                .cloned()
                .collect();
            for child in children {
                let node = match self.nodes.remove(&child) {
                    Some(node) => node,
                    None => continue,
                };
                let new_key = format!("{}{}", dst, &child[src.len()..]);
                self.nodes.insert(new_key, node);
            }
        }
        let node = match self.nodes.remove(&src) {
            Some(node) => node,
            None => return Err(FsError::NotFound),
        };
        self.nodes.insert(dst.clone(), node);
        if let Some(parent) = Self::parent_of(&src) {
            if let Some(parent) = self.nodes.get_mut(&parent) {
                parent.mtime = now;
            }
        }
        if let Some(parent) = Self::parent_of(&dst) {
            if let Some(parent) = self.nodes.get_mut(&parent) {
                parent.mtime = now;
            }
        }
        Ok(())
    }
}
