//! Union/overlay filesystem: the read-only system package as lower layer and a
//! writable [`TmpFs`](crate::tmpfs::TmpFs) as upper layer.
//!
//! The root filesystem of the VFS is an overlay:
//!
//! * reads come from the upper layer when the path was modified there and from
//!   the package otherwise (files are copied up lazily on first write),
//! * directories are merged, upper entries win,
//! * deletes of lower-layer files are recorded as whiteouts (no data has to be
//!   copied just to hide a file),
//! * writes always go to the upper layer, which is what makes `/etc`
//!   configurable at runtime without touching the read-only package.
//!
//! The overlay maps the inode spaces of both layers into its own stable inode
//! numbers, so an open file description keeps working across copy-up.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::FileStat;

use crate::path;
use crate::ramfs::{encode_dir, DirEntry, FileKind, Fs, Inode, RawEntry, ROOT_INO};

struct Node {
    path: String,
    upper: Option<Inode>,
    lower: Option<Inode>,
    kind: FileKind,
}

struct State {
    next_ino: Inode,
    nodes: BTreeMap<Inode, Node>,
    by_upper: BTreeMap<Inode, Inode>,
    by_lower: BTreeMap<Inode, Inode>,
    /// Lower-layer paths that were deleted; hides the path and everything
    /// below it, but never an upper-layer entry.
    whiteouts: BTreeSet<String>,
}

/// Overlay of a read-only lower filesystem and a writable upper filesystem.
pub struct OverlayFs<'a> {
    lower: Arc<dyn Fs + 'a>,
    upper: Arc<dyn Fs + 'a>,
    state: RefCell<State>,
}

impl<'a> OverlayFs<'a> {
    /// Build an overlay. Both filesystems must have a root.
    pub fn new(lower: Arc<dyn Fs + 'a>, upper: Arc<dyn Fs + 'a>) -> Self {
        let lower_root = lower.root();
        let upper_root = upper.root();
        let mut nodes = BTreeMap::new();
        nodes.insert(
            ROOT_INO,
            Node {
                path: String::from("/"),
                upper: Some(upper_root),
                lower: Some(lower_root),
                kind: FileKind::Directory,
            },
        );
        let mut by_upper = BTreeMap::new();
        by_upper.insert(upper_root, ROOT_INO);
        let mut by_lower = BTreeMap::new();
        by_lower.insert(lower_root, ROOT_INO);
        Self {
            lower,
            upper,
            state: RefCell::new(State {
                next_ino: ROOT_INO + 1,
                nodes,
                by_upper,
                by_lower,
                whiteouts: BTreeSet::new(),
            }),
        }
    }

    /// The writable upper layer (for direct diagnostics/tests).
    pub fn upper(&self) -> &Arc<dyn Fs + 'a> {
        &self.upper
    }

    /// The read-only lower layer.
    pub fn lower(&self) -> &Arc<dyn Fs + 'a> {
        &self.lower
    }

    fn alloc_ino(state: &mut State) -> Inode {
        let ino = state.next_ino;
        state.next_ino = state.next_ino.wrapping_add(1);
        if state.next_ino == 0 {
            state.next_ino = 1;
        }
        ino
    }

    /// Is the lower entry at `path` hidden by a whiteout?
    fn lower_hidden(state: &State, path: &str) -> bool {
        state.whiteouts.iter().any(|whiteout| {
            path == whiteout
                || (path.starts_with(whiteout.as_str())
                    && path.as_bytes().get(whiteout.len()) == Some(&b'/'))
        })
    }

    fn node_info(
        &self,
        ino: Inode,
    ) -> Result<(String, FileKind, Option<Inode>, Option<Inode>), Errno> {
        let state = self.state.borrow();
        let node = state.nodes.get(&ino).ok_or(Errno::NoEnt)?;
        Ok((node.path.clone(), node.kind, node.upper, node.lower))
    }

    /// Attach a real upper inode to an overlay inode.
    fn attach_upper(&self, ino: Inode, upper_ino: Inode) {
        let mut state = self.state.borrow_mut();
        state.by_upper.insert(upper_ino, ino);
        if let Some(node) = state.nodes.get_mut(&ino) {
            node.upper = Some(upper_ino);
        }
    }

    fn lookup_impl(&self, path: &str) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Ok(ROOT_INO);
        }
        let upper_ino = self.upper.lookup(&path).ok();
        let lower_ino = self.lower.lookup(&path).ok();

        if upper_ino.is_none() {
            if lower_ino.is_none() {
                return Err(Errno::NoEnt);
            }
            if Self::lower_hidden(&self.state.borrow(), &path) {
                return Err(Errno::NoEnt);
            }
        }

        let kind = if let Some(ino) = upper_ino {
            self.upper.kind(ino)?
        } else {
            self.lower.kind(lower_ino.ok_or(Errno::NoEnt)?)?
        };

        let mut state = self.state.borrow_mut();
        let existing = upper_ino
            .and_then(|ino| state.by_upper.get(&ino).copied())
            .or_else(|| lower_ino.and_then(|ino| state.by_lower.get(&ino).copied()));
        let ino = existing.unwrap_or_else(|| Self::alloc_ino(&mut state));
        {
            let node = state.nodes.entry(ino).or_insert_with(|| Node {
                path: path.clone(),
                upper: None,
                lower: None,
                kind,
            });
            node.path = path;
            node.kind = kind;
            if let Some(real) = upper_ino {
                node.upper = Some(real);
            }
            if let Some(real) = lower_ino {
                node.lower = Some(real);
            }
        }
        if let Some(real) = upper_ino {
            state.by_upper.insert(real, ino);
        }
        if let Some(real) = lower_ino {
            state.by_lower.insert(real, ino);
        }
        Ok(ino)
    }

    fn ensure_upper_parents(&self, path: &str) -> Result<(), Errno> {
        let parent = path::parent(path).ok_or(Errno::Inval)?;
        let mut prefix = String::new();
        for component in parent.split('/').filter(|part| !part.is_empty()) {
            prefix.push('/');
            prefix.push_str(component);
            match self.upper.lookup(&prefix) {
                Ok(ino) => {
                    if !self.upper.stat(ino)?.is_dir {
                        return Err(Errno::NotDir);
                    }
                }
                Err(Errno::NoEnt) => {
                    self.upper.mkdir(&prefix, 0o755)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn ensure_upper_dir(&self, path: &str) -> Result<Inode, Errno> {
        if path == "/" {
            return Ok(self.upper.root());
        }
        self.ensure_upper_parents(path)?;
        match self.upper.lookup(path) {
            Ok(ino) => {
                if !self.upper.stat(ino)?.is_dir {
                    return Err(Errno::NotDir);
                }
                Ok(ino)
            }
            Err(Errno::NoEnt) => self.upper.mkdir(path, 0o755),
            Err(error) => Err(error),
        }
    }

    fn lower_contents(&self, ino: Inode) -> Result<Vec<u8>, Errno> {
        let stat = self.lower.stat(ino)?;
        if stat.is_dir {
            return Err(Errno::IsDir);
        }
        let size = usize::try_from(stat.size).map_err(|_| Errno::Inval)?;
        let mut data = alloc::vec![0u8; size];
        let mut offset = 0usize;
        while offset < size {
            let written = self.lower.read(ino, offset as u64, &mut data[offset..])?;
            if written == 0 {
                break;
            }
            offset += written;
        }
        data.truncate(offset);
        Ok(data)
    }

    /// Copy one lower entry into the upper layer; returns the upper inode.
    fn ensure_upper(&self, ino: Inode) -> Result<Inode, Errno> {
        let (path, kind, upper, lower) = self.node_info(ino)?;
        if let Some(upper) = upper {
            return Ok(upper);
        }
        let lower = lower.ok_or(Errno::NoEnt)?;
        match kind {
            FileKind::Directory => {
                let upper = self.ensure_upper_dir(&path)?;
                self.attach_upper(ino, upper);
                Ok(upper)
            }
            FileKind::CharDevice(_) => Err(Errno::Inval),
            FileKind::Regular => {
                let data = self.lower_contents(lower)?;
                self.ensure_upper_parents(&path)?;
                let upper = match self.upper.lookup(&path) {
                    Ok(existing) => existing,
                    Err(Errno::NoEnt) => self.upper.create(&path, 0o644)?,
                    Err(error) => return Err(error),
                };
                if !data.is_empty() {
                    self.upper.write(upper, 0, &data)?;
                }
                self.attach_upper(ino, upper);
                Ok(upper)
            }
        }
    }

    fn copy_up_tree(&self, ino: Inode, depth: usize) -> Result<(), Errno> {
        if depth > 64 {
            return Err(Errno::Inval);
        }
        let (path, kind, _, _) = self.node_info(ino)?;
        self.ensure_upper(ino)?;
        if kind == FileKind::Directory {
            // Force the merged child list before attaching upper, then copy
            // every lower child that is still visible.
            let children = self.entries(ino)?;
            for child in children {
                let child_path = if path == "/" {
                    alloc::format!("/{}", child.name)
                } else {
                    alloc::format!("{path}/{}", child.name)
                };
                let child_ino = self.lookup_impl(&child_path)?;
                self.copy_up_tree(child_ino, depth + 1)?;
            }
        }
        Ok(())
    }
}

impl Fs for OverlayFs<'_> {
    fn lookup(&self, path: &str) -> Result<Inode, Errno> {
        self.lookup_impl(path)
    }

    fn read(&self, ino: Inode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let (_, _, upper, lower) = self.node_info(ino)?;
        if let Some(upper) = upper {
            self.upper.read(upper, off, buf)
        } else if let Some(lower) = lower {
            self.lower.read(lower, off, buf)
        } else {
            Err(Errno::NoEnt)
        }
    }

    fn readdir(&self, ino: Inode, off: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let (path, kind, _, _) = self.node_info(ino)?;
        if kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        let parent_ino = if path == "/" {
            ROOT_INO
        } else {
            self.lookup_impl(path::parent(&path).unwrap_or("/"))?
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

    fn stat(&self, ino: Inode) -> Result<FileStat, Errno> {
        let (_, kind, upper, lower) = self.node_info(ino)?;
        if let Some(upper) = upper {
            self.upper.stat(upper)
        } else if let Some(lower) = lower {
            self.lower.stat(lower)
        } else {
            Ok(FileStat {
                size: 0,
                mode: kind.type_bits() | 0o755,
                ino,
                nlink: 1,
                is_dir: kind == FileKind::Directory,
            })
        }
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        Ok(self.node_info(ino)?.1)
    }

    fn entries(&self, ino: Inode) -> Result<Vec<DirEntry>, Errno> {
        let (path, kind, upper, lower) = self.node_info(ino)?;
        if kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        let mut names: BTreeMap<String, (Option<Inode>, Option<Inode>)> = BTreeMap::new();
        if let Some(upper_ino) = upper {
            for entry in self.upper.entries(upper_ino)? {
                if entry.name == "." || entry.name == ".." {
                    continue;
                }
                names.entry(entry.name).or_default().0 = Some(entry.ino);
            }
        }
        if let Some(lower_ino) = lower {
            for entry in self.lower.entries(lower_ino)? {
                if entry.name == "." || entry.name == ".." {
                    continue;
                }
                names.entry(entry.name).or_default().1 = Some(entry.ino);
            }
        }
        let mut result = Vec::new();
        for (name, (upper_ino, lower_ino)) in names {
            let child_path = if path == "/" {
                alloc::format!("/{name}")
            } else {
                alloc::format!("{path}/{name}")
            };
            if upper_ino.is_none() && Self::lower_hidden(&self.state.borrow(), &child_path) {
                continue;
            }
            let child_ino = self.lookup_impl(&child_path)?;
            let kind = if let Some(upper_ino) = upper_ino {
                self.upper.kind(upper_ino)?
            } else if let Some(lower_ino) = lower_ino {
                self.lower.kind(lower_ino)?
            } else {
                FileKind::Regular
            };
            result.push(DirEntry {
                name,
                ino: child_ino,
                kind,
                size: 0,
            });
        }
        Ok(result)
    }

    fn write(&self, ino: Inode, off: u64, buf: &[u8]) -> Result<usize, Errno> {
        let upper = self.ensure_upper(ino)?;
        self.upper.write(upper, off, buf)
    }

    fn truncate(&self, ino: Inode, size: u64) -> Result<(), Errno> {
        let upper = self.ensure_upper(ino)?;
        self.upper.truncate(upper, size)
    }

    fn create(&self, path: &str, mode: u32) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        if self.lookup_impl(&path).is_ok() {
            return Err(Errno::Exists);
        }
        self.ensure_upper_parents(&path)?;
        let upper = self.upper.create(&path, mode)?;
        let ino = {
            let mut state = self.state.borrow_mut();
            let ino = Self::alloc_ino(&mut state);
            state.nodes.insert(
                ino,
                Node {
                    path: path.clone(),
                    upper: Some(upper),
                    lower: None,
                    kind: FileKind::Regular,
                },
            );
            state.by_upper.insert(upper, ino);
            ino
        };
        Ok(ino)
    }

    fn mkdir(&self, path: &str, mode: u32) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        if self.lookup_impl(&path).is_ok() {
            return Err(Errno::Exists);
        }
        self.ensure_upper_parents(&path)?;
        let upper = self.upper.mkdir(&path, mode)?;
        let ino = {
            let mut state = self.state.borrow_mut();
            let ino = Self::alloc_ino(&mut state);
            state.nodes.insert(
                ino,
                Node {
                    path: path.clone(),
                    upper: Some(upper),
                    lower: None,
                    kind: FileKind::Directory,
                },
            );
            state.by_upper.insert(upper, ino);
            ino
        };
        Ok(ino)
    }

    fn unlink(&self, path: &str) -> Result<(), Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Err(Errno::Busy);
        }
        let ino = self.lookup_impl(&path)?;
        let (_, kind, upper, lower) = self.node_info(ino)?;
        if kind == FileKind::Directory && !self.entries(ino)?.is_empty() {
            return Err(Errno::Busy);
        }
        if upper.is_some() {
            self.upper.unlink(&path)?;
        }
        if lower.is_some() {
            self.state.borrow_mut().whiteouts.insert(path);
        }
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        let from = path::normalize(from)?;
        let to = path::normalize(to)?;
        if from == to {
            return Ok(());
        }
        if from == "/" || to == "/" {
            return Err(Errno::Inval);
        }
        let source = self.lookup_impl(&from)?;
        let (_, kind, _, lower) = self.node_info(source)?;
        // Copy the whole tree up so children follow the moved directory.
        self.copy_up_tree(source, 0)?;

        if kind == FileKind::Directory && to.starts_with(&alloc::format!("{from}/")) {
            return Err(Errno::Inval);
        }
        // Overwrite a regular destination file silently; directories only when
        // they are empty.
        if let Ok(dest) = self.lookup_impl(&to) {
            let (_, dest_kind, _, _) = self.node_info(dest)?;
            if dest_kind == FileKind::Directory && !self.entries(dest)?.is_empty() {
                return Err(Errno::Exists);
            }
            self.unlink(&to)?;
        }
        self.ensure_upper_parents(&to)?;
        self.upper.rename(&from, &to)?;
        if lower.is_some() {
            self.state.borrow_mut().whiteouts.insert(from.clone());
        }
        // Update the cached paths of the moved subtree.
        let mut state = self.state.borrow_mut();
        let prefix = alloc::format!("{from}/");
        let replacement = alloc::format!("{to}/");
        for node in state.nodes.values_mut() {
            if node.path == from {
                node.path = to.clone();
            } else if let Some(rest) = node.path.strip_prefix(&prefix) {
                node.path = alloc::format!("{replacement}{rest}");
            }
        }
        Ok(())
    }

    fn fsync(&self, ino: Inode) -> Result<(), Errno> {
        let (_, _, upper, lower) = self.node_info(ino)?;
        if let Some(upper) = upper {
            self.upper.fsync(upper)
        } else if let Some(lower) = lower {
            self.lower.fsync(lower)
        } else {
            Ok(())
        }
    }

    fn is_writable(&self) -> bool {
        true
    }
}

impl<'a> From<OverlayFs<'a>> for Arc<dyn Fs + 'a> {
    fn from(fs: OverlayFs<'a>) -> Self {
        Arc::new(fs)
    }
}

impl<'a, 'b: 'a> From<&'b OverlayFs<'a>> for &'b dyn Fs {
    fn from(fs: &'b OverlayFs<'a>) -> Self {
        fs
    }
}
