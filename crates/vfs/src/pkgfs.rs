//! Read-only root filesystem over an RKPK system package (`system.rkos`).
//!
//! The package is a flat list of absolute paths with 16-byte-aligned payloads
//! (see `rkos-pkg`). This adapter turns it into the inode tree the VFS needs;
//! file bytes stay in the package buffer (no copy).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::FileStat;
use rkos_pkg::{EntryKind, Pkg};

use crate::path;
use crate::ramfs::{
    encode_dir, DirEntry, FileKind, Fs, Inode, RawEntry, ROOT_INO, S_IFDIR, S_IFREG,
};

struct Node {
    path: String,
    kind: FileKind,
    mode: u32,
    size: u64,
    parent: Inode,
    children: BTreeMap<String, Inode>,
}

/// Read-only filesystem view over a parsed [`Pkg`].
pub struct PkgFs<'a> {
    pkg: Pkg<'a>,
    nodes: BTreeMap<Inode, Node>,
    next_ino: Inode,
}

impl<'a> PkgFs<'a> {
    /// Index all package entries into an inode tree.
    pub fn new(pkg: Pkg<'a>) -> Self {
        let entries: Vec<(String, EntryKind, bool, u32)> = pkg
            .entries()
            .iter()
            .map(|entry| {
                (
                    entry.name.clone(),
                    entry.kind,
                    entry.executable,
                    entry.data_size,
                )
            })
            .collect();
        let mut fs = Self {
            pkg,
            nodes: BTreeMap::new(),
            next_ino: ROOT_INO + 1,
        };
        fs.nodes.insert(
            ROOT_INO,
            Node {
                path: String::from("/"),
                kind: FileKind::Directory,
                mode: 0o755,
                size: 0,
                parent: ROOT_INO,
                children: BTreeMap::new(),
            },
        );
        let mut queue: Vec<String> = alloc::vec![String::from("/")];
        // Ensure explicit directories and parents exist.
        for (path, kind, executable, size) in entries {
            let mut current = String::from("/");
            let components: Vec<&str> = path[1..].split('/').collect();
            for (index, component) in components.iter().enumerate() {
                let child_path = if current == "/" {
                    alloc::format!("/{component}")
                } else {
                    alloc::format!("{current}/{component}")
                };
                let child = fs
                    .nodes
                    .get(&fs.node_id(&current))
                    .and_then(|node| node.children.get(*component).copied());
                if let Some(existing) = child {
                    current = fs
                        .nodes
                        .get(&existing)
                        .map(|n| n.path.clone())
                        .unwrap_or(child_path);
                    continue;
                }
                let is_final = index + 1 == components.len();
                let node_kind = if is_final && kind != EntryKind::Directory {
                    FileKind::Regular
                } else {
                    FileKind::Directory
                };
                let mode = if node_kind == FileKind::Directory || executable {
                    0o755
                } else {
                    0o644
                };
                let parent = fs.node_id(&current);
                let ino = fs.alloc_ino();
                fs.nodes.insert(
                    ino,
                    Node {
                        path: child_path.clone(),
                        kind: node_kind,
                        mode,
                        size: if is_final && node_kind == FileKind::Regular {
                            u64::from(size)
                        } else {
                            0
                        },
                        parent,
                        children: BTreeMap::new(),
                    },
                );
                if let Some(parent_node) = fs.nodes.get_mut(&parent) {
                    parent_node.children.insert(String::from(*component), ino);
                }
                current = child_path;
            }
            let _ = &mut queue;
        }
        fs
    }

    fn alloc_ino(&mut self) -> Inode {
        let ino = self.next_ino;
        self.next_ino = self.next_ino.wrapping_add(1);
        if self.next_ino == 0 {
            self.next_ino = 1;
        }
        ino
    }

    fn node_id(&self, path: &str) -> Inode {
        self.nodes
            .iter()
            .find(|(_, node)| node.path == path)
            .map(|(ino, _)| *ino)
            .unwrap_or(ROOT_INO)
    }

    fn node(&self, ino: Inode) -> Result<&Node, Errno> {
        self.nodes.get(&ino).ok_or(Errno::NoEnt)
    }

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

    /// The parsed package.
    pub fn package(&self) -> &Pkg<'a> {
        &self.pkg
    }

    /// Package entry for `path`.
    pub fn entry(&self, path: &str) -> Option<rkos_pkg::PkgEntry> {
        self.pkg.entry(path)
    }

    /// Raw payload of a file.
    pub fn file_data(&self, ino: Inode) -> Result<&'a [u8], Errno> {
        let node = self.node(ino)?;
        if node.kind != FileKind::Regular {
            return Err(Errno::IsDir);
        }
        self.pkg.lookup(&node.path).ok_or(Errno::NoEnt)
    }
}

impl Fs for PkgFs<'_> {
    fn lookup(&self, path: &str) -> Result<Inode, Errno> {
        self.walk(path)
    }

    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let data = self.file_data(ino)?;
        let off = usize::try_from(off).map_err(|_| Errno::Inval)?;
        if off >= data.len() {
            return Ok(0);
        }
        let count = buf.len().min(data.len() - off);
        buf[..count].copy_from_slice(&data[off..off + count]);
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
            size: node.size,
            mode: node.kind.type_bits() | (node.mode & 0o7777),
            ino,
            nlink: if node.kind == FileKind::Directory {
                2
            } else {
                1
            },
            is_dir: node.kind == FileKind::Directory,
        })
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        Ok(self.node(ino)?.kind)
    }

    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        let node = self.node(ino)?;
        if node.kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        Ok(node
            .children
            .iter()
            .filter_map(|(name, &child_ino)| {
                let child = self.nodes.get(&child_ino)?;
                Some(DirEntry {
                    name: name.clone(),
                    ino: child_ino,
                    kind: child.kind,
                    size: child.size,
                })
            })
            .collect())
    }
}

impl core::fmt::Debug for PkgFs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PkgFs")
            .field("entries", &self.nodes.len())
            .finish()
    }
}

impl<'a, 'b: 'a> From<&'b PkgFs<'a>> for &'b dyn Fs {
    fn from(fs: &'b PkgFs<'a>) -> Self {
        fs
    }
}

impl<'a> From<PkgFs<'a>> for Arc<dyn Fs + 'a> {
    fn from(fs: PkgFs<'a>) -> Self {
        Arc::new(fs)
    }
}

// Keep the S_IF bits referenced so `mode_of` stays useful for future callers.
const _: u32 = S_IFDIR | S_IFREG;
