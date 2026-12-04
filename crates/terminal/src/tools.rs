//! Automatic tool discovery and path lookup for the shell.
//!
//! Programs are plain ELF files in the search path (`ShellContext::search_paths`,
//! by default only `/apps`). [`discover`] scans the path, verifies the ELF magic
//! and derives the command name from the file name (`hello.elf` -> `hello`).
//! [`find`] implements the PATH lookup used by [`crate::Shell::execute_line`],
//! [`list_dir`]/[`complete_entries`] feed the `tools` command and Tab
//! completion.
//!
//! Discovery is filesystem-agnostic: it uses the same overlay as the shell
//! (mounts first, then the read-only initramfs, then the RAMFS), so `/apps` may
//! live in the initramfs or on a writable mount.
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::shell::ShellContext;

/// Magic bytes of every ELF file.
pub const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];

/// Largest file whose header is inspected by discovery (defensive bound).
pub const MAX_ELF_SCAN: u64 = 16 * 1024 * 1024;

/// One discovered executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    /// Command name without the `.elf` suffix (e.g. `hello`).
    pub name: String,
    /// Absolute path of the ELF file.
    pub path: String,
    /// Display label (start menu / listings); currently the command name.
    pub label: String,
}

/// One directory entry across all filesystem layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
}

/// Whether `bytes` starts with the ELF magic.
pub fn is_elf(bytes: &[u8]) -> bool {
    bytes.starts_with(&ELF_MAGIC)
}

/// Derive the command name from a file name (`hello.elf` -> `hello`).
pub fn tool_name(file_name: &str) -> String {
    match file_name.strip_suffix(".elf") {
        Some(stem) if !stem.is_empty() => String::from(stem),
        _ => String::from(file_name),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn push_unique(entries: &mut Vec<Entry>, name: String, is_dir: bool) {
    if !entries.iter().any(|entry| entry.name == name) {
        entries.push(Entry { name, is_dir });
    }
}

/// Whether `path` exists as a file or directory in any layer.
pub fn exists(ctx: &ShellContext, path: &str) -> bool {
    if let Some(mounted) = ctx.find_mount(path) {
        return mounted.fs.is_dir(path) || mounted.fs.size(path).is_some();
    }
    if let Some(ro) = ctx.initramfs {
        if ro.is_dir(path) || ro.read(path).is_some() {
            return true;
        }
    }
    ctx.fs.exists(path) || crate::mount::is_mount_dir(ctx.mounts, path)
}

/// Whether `path` names a directory in any layer.
pub fn is_dir(ctx: &ShellContext, path: &str) -> bool {
    if let Some(mounted) = ctx.find_mount(path) {
        return mounted.fs.is_dir(path);
    }
    if let Some(ro) = ctx.initramfs {
        if ro.is_dir(path) {
            return true;
        }
    }
    ctx.fs.is_dir(path) || crate::mount::is_mount_dir(ctx.mounts, path)
}

/// Read a whole file from the first layer that has it.
pub fn read_file(ctx: &ShellContext, path: &str) -> Option<Vec<u8>> {
    if let Some(mounted) = ctx.find_mount(path) {
        return mounted.fs.read(path);
    }
    if let Some(ro) = ctx.initramfs {
        if let Some(bytes) = ro.read(path) {
            return Some(bytes.to_vec());
        }
    }
    ctx.fs.read(path)
}

/// Whether `path` is a regular file starting with the ELF magic.
pub fn is_elf_file(ctx: &ShellContext, path: &str) -> bool {
    if let Some(mounted) = ctx.find_mount(path) {
        if mounted.fs.is_dir(path) {
            return false;
        }
        if mounted.fs.size(path).unwrap_or(0) > MAX_ELF_SCAN {
            return false;
        }
        return mounted
            .fs
            .read_prefix(path, ELF_MAGIC.len())
            .is_some_and(|bytes| is_elf(&bytes));
    }
    if let Some(ro) = ctx.initramfs {
        if let Some(bytes) = ro.read(path) {
            return is_elf(bytes);
        }
        if ro.is_dir(path) {
            return false;
        }
    }
    ctx.fs
        .read_prefix(path, ELF_MAGIC.len())
        .map(|bytes| is_elf(&bytes))
        .unwrap_or(false)
}

/// List the entries of `dir` across all layers (mounts first, then initramfs,
/// then RAMFS). Mount points below `dir` appear as virtual directories.
pub fn list_dir(ctx: &ShellContext, dir: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    if let Some(mounted) = ctx.find_mount(dir) {
        if mounted.fs.is_dir(dir) {
            for name in mounted.fs.list(dir) {
                let child = join(dir, &name);
                let is_dir = mounted.fs.is_dir(&child);
                push_unique(&mut entries, name, is_dir);
            }
        }
    } else {
        if let Some(ro) = ctx.initramfs {
            if ro.is_dir(dir) {
                for name in ro.list(dir) {
                    let child = join(dir, &name);
                    let is_dir = ro.is_dir(&child);
                    push_unique(&mut entries, name, is_dir);
                }
            }
        }
        if ctx.fs.is_dir(dir) {
            for entry in ctx.fs.list(dir) {
                push_unique(&mut entries, entry.name, entry.is_dir);
            }
        }
    }
    for name in crate::mount::mount_children(ctx.mounts, dir) {
        push_unique(&mut entries, name, true);
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

/// Scan the search path and return every ELF tool, sorted by name.
///
/// The first entry wins when two search paths contain the same name. Paths may
/// be absolute or relative to the shell root.
pub fn discover(ctx: &ShellContext) -> Vec<Tool> {
    let mut tools: Vec<Tool> = Vec::new();
    for dir in ctx.search_paths {
        let dir = dir.trim_end_matches('/');
        let dir = if dir.is_empty() { "/" } else { dir };
        for entry in list_dir(ctx, dir) {
            if entry.is_dir {
                continue;
            }
            let name = tool_name(&entry.name);
            if name.is_empty() || tools.iter().any(|tool| tool.name == name) {
                continue;
            }
            let path = join(dir, &entry.name);
            if !is_elf_file(ctx, &path) {
                continue;
            }
            tools.push(Tool {
                label: name.clone(),
                name,
                path,
            });
        }
    }
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools
}

/// PATH lookup for a command name: tries `<name>` and `<name>.elf` per path.
pub fn find(ctx: &ShellContext, name: &str) -> Option<Tool> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    for dir in ctx.search_paths {
        let dir = dir.trim_end_matches('/');
        let dir = if dir.is_empty() { "/" } else { dir };
        let candidates: [String; 2] = if name.ends_with(".elf") {
            [String::from(name), String::new()]
        } else {
            [String::from(name), format!("{name}.elf")]
        };
        for candidate in candidates {
            if candidate.is_empty() {
                continue;
            }
            let path = join(dir, &candidate);
            if is_elf_file(ctx, &path) {
                return Some(Tool {
                    name: tool_name(&candidate),
                    label: tool_name(&candidate),
                    path,
                });
            }
        }
    }
    None
}

/// Tab-completion candidates for a file/directory token.
///
/// `token` may be empty, a bare name (`note`) or a path (`/apps/no`,
/// `../lib/`). Directories get a trailing `/`. With `dirs_only` (for `cd`)
/// files are skipped.
pub fn complete_entries(ctx: &ShellContext, token: &str, dirs_only: bool) -> Vec<String> {
    let (prefix, base) = match token.rfind('/') {
        Some(index) => (&token[..=index], &token[index + 1..]),
        None => ("", token),
    };
    let directory = if prefix.is_empty() {
        ctx.cwd.clone()
    } else {
        let raw = prefix.trim_end_matches('/');
        let raw = if raw.is_empty() { "/" } else { raw };
        ctx.fs.resolve(raw, &ctx.cwd)
    };
    let mut out: Vec<String> = Vec::new();
    for entry in list_dir(ctx, &directory) {
        if dirs_only && !entry.is_dir {
            continue;
        }
        if !entry.name.starts_with(base) {
            continue;
        }
        let mut candidate = String::from(prefix);
        candidate.push_str(&entry.name);
        if entry.is_dir {
            candidate.push('/');
        }
        if !out.iter().any(|known| known == &candidate) {
            out.push(candidate);
        }
        if out.len() >= 64 {
            break;
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elf_magic_and_names() {
        assert!(is_elf(b"\x7fELF\x02\x01"));
        assert!(!is_elf(b"\x7fEL"));
        assert!(!is_elf(b"plain text"));
        assert_eq!(tool_name("hello.elf"), "hello");
        assert_eq!(tool_name("hello"), "hello");
        assert_eq!(tool_name(".elf"), ".elf");
    }
}
