//! Writable mounts for the shell.
//!
//! Next to its small writable [`crate::ramfs::RamFs`] and the read-only
//! [`crate::rofs::ReadOnlyFs`] initramfs view, the shell can route paths into
//! platform-provided, persistent filesystems. The kernel mounts the data disk
//! as `/disk` (FAT32 on virtio-blk) and installs a [`Mount`] for it; the shell
//! then resolves `write /disk/x.txt` into that mount instead of its scratch
//! RAMFS.
//!
//! # Lookup order
//!
//! For an absolute path the shell asks, in this order:
//!
//! 1. the mounted filesystem with the **longest matching prefix** ([`Mount`]),
//! 2. the read-only initramfs view ([`crate::rofs::ReadOnlyFs`]),
//! 3. the writable RAMFS ([`crate::ramfs::RamFs`]).
//!
//! A mount shadows the other two below its prefix: `/disk` hides a RAMFS
//! directory of the same name.
//!
//! # Path conventions
//!
//! All paths are absolute and normalised (no `.`/`..`, no trailing slash except
//! for the root `/`). Mounted filesystems receive the path **including the
//! mount prefix** (`/disk/report.txt`, not `/report.txt`), so an adapter over a
//! VFS with a `/disk` mount can forward the path unchanged.

use alloc::string::String;
use alloc::vec::Vec;

/// Errors reported by a mounted filesystem.
///
/// Mirrors [`crate::ramfs::FsError`] so the shell can print the same German
/// error texts for all filesystems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountError {
    /// The path does not exist.
    NotFound,
    /// The path already exists (and was not expected to).
    Exists,
    /// A path component (or the parent directory) is not a directory.
    NotADirectory,
    /// The path denotes a directory, but a file operation was requested.
    IsADirectory,
    /// The filesystem is read-only.
    ReadOnly,
    /// No space left on the device.
    NoSpace,
    /// The block device or filesystem reported an I/O error.
    Io,
    /// The operation is not supported by this filesystem.
    Unsupported,
}

impl MountError {
    /// German, ASCII-only error text (matches `FsError::as_str`).
    pub fn as_str(&self) -> &'static str {
        match self {
            MountError::NotFound => "nicht gefunden",
            MountError::Exists => "existiert bereits",
            MountError::NotADirectory => "kein Verzeichnis",
            MountError::IsADirectory => "ist ein Verzeichnis",
            MountError::ReadOnly => "read-only filesystem",
            MountError::NoSpace => "kein Platz",
            MountError::Io => "E/A-Fehler",
            MountError::Unsupported => "nicht unterstuetzt",
        }
    }
}

/// A writable filesystem mounted below `prefix`.
///
/// Implementations are shared as `&'static`, so they must be `Send + Sync`
/// (required for a `static MOUNTS: &[Mount]`). Methods take `&self`; a
/// block-device adapter typically guards its state with a lock and/or forwards
/// to the kernel's VFS.
pub trait MountFs: Send + Sync {
    /// Whether `path` exists and is a directory.
    fn is_dir(&self, path: &str) -> bool;

    /// Names of the immediate children of the directory `dir`.
    fn list(&self, dir: &str) -> Vec<String>;

    /// Contents of the regular file `path`, or `None`.
    fn read(&self, path: &str) -> Option<Vec<u8>>;

    /// First `max` bytes of `path` (default: read the file and truncate).
    ///
    /// Tool discovery only needs the ELF magic; big binaries stay out of the
    /// shell heap when an implementation overrides this.
    fn read_prefix(&self, path: &str, max: usize) -> Option<Vec<u8>> {
        self.read(path).map(|mut data| {
            data.truncate(max);
            data
        })
    }

    /// Size of the regular file `path` in bytes, or `None`.
    fn size(&self, path: &str) -> Option<u64>;

    /// Create or replace the regular file `path`.
    fn write(&self, path: &str, data: &[u8]) -> Result<(), MountError>;

    /// Create the directory `path`.
    fn mkdir(&self, path: &str) -> Result<(), MountError>;

    /// Remove the file or directory `path` (directories recursively).
    fn remove(&self, path: &str) -> Result<(), MountError>;
}

/// One entry of the shell's mount table, e.g. `/disk`.
pub struct Mount {
    /// Absolute prefix this filesystem is mounted at (no trailing slash).
    pub prefix: &'static str,
    /// The mounted, writable filesystem.
    pub fs: &'static dyn MountFs,
}

/// Whether `prefix` matches `path` (equal, or a path component boundary).
fn prefix_matches(prefix: &str, path: &str) -> bool {
    if prefix.is_empty() {
        // A mount at "/" covers everything.
        return true;
    }
    path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// Find the mounted filesystem with the longest matching prefix.
pub fn find_mount(mounts: &'static [Mount], path: &str) -> Option<&'static Mount> {
    let mut best: Option<&'static Mount> = None;
    let mut best_len = 0usize;
    for mount in mounts {
        let prefix = mount.prefix.trim_end_matches('/');
        if prefix_matches(prefix, path) && (best.is_none() || prefix.len() > best_len) {
            best = Some(mount);
            best_len = prefix.len();
        }
    }
    best
}

/// Whether `path` is a directory that only exists because of the mount table.
///
/// This is true for the root `/`, for mount points themselves (`/disk`) and for
/// intermediate directories implied by a deeper mount (`/mnt` for `/mnt/usb`).
/// The shell uses it so `cd /disk` works even before anything was created.
pub fn is_mount_dir(mounts: &[Mount], path: &str) -> bool {
    if path == "/" {
        return true;
    }
    for mount in mounts {
        let prefix = mount.prefix.trim_end_matches('/');
        if prefix.is_empty() {
            return true;
        }
        if prefix == path
            || (prefix.starts_with(path) && prefix.as_bytes().get(path.len()) == Some(&b'/'))
        {
            return true;
        }
    }
    false
}

/// Directory names directly below `dir` that are implied by mount prefixes.
///
/// For `dir == "/"` and a mount at `/disk` this returns `["disk"]`, so `ls /`
/// lists the mount point even when no filesystem provides it.
pub fn mount_children(mounts: &[Mount], dir: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for mount in mounts {
        let prefix = mount.prefix.trim_end_matches('/');
        if prefix.is_empty() || prefix == dir {
            continue;
        }
        let rest = if dir == "/" {
            prefix.strip_prefix('/')
        } else if let Some(rest) = prefix.strip_prefix(dir) {
            rest.strip_prefix('/')
        } else {
            None
        };
        let Some(rest) = rest else { continue };
        let Some(name) = rest.split('/').next() else {
            continue;
        };
        if !name.is_empty() && !names.iter().any(|known| known == name) {
            names.push(String::from(name));
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    struct DummyFs;

    impl MountFs for DummyFs {
        fn is_dir(&self, _path: &str) -> bool {
            false
        }
        fn list(&self, _dir: &str) -> Vec<String> {
            Vec::new()
        }
        fn read(&self, _path: &str) -> Option<Vec<u8>> {
            None
        }
        fn size(&self, _path: &str) -> Option<u64> {
            None
        }
        fn write(&self, _path: &str, _data: &[u8]) -> Result<(), MountError> {
            Err(MountError::Unsupported)
        }
        fn mkdir(&self, _path: &str) -> Result<(), MountError> {
            Err(MountError::Unsupported)
        }
        fn remove(&self, _path: &str) -> Result<(), MountError> {
            Err(MountError::Unsupported)
        }
    }

    static FS: DummyFs = DummyFs;

    // Exactly the pattern the kernel uses: a `static` mount table must work,
    // which requires `Mount: Sync` (hence `MountFs: Send + Sync`).
    static STATIC_MOUNTS: [Mount; 1] = [Mount {
        prefix: "/disk",
        fs: &FS,
    }];

    fn mounts() -> &'static [Mount] {
        // Leaked per call: fine for tests.
        alloc::boxed::Box::leak(
            vec![
                Mount {
                    prefix: "/disk",
                    fs: &FS,
                },
                Mount {
                    prefix: "/disk2",
                    fs: &FS,
                },
                Mount {
                    prefix: "/mnt/usb",
                    fs: &FS,
                },
            ]
            .into_boxed_slice(),
        )
    }

    #[test]
    fn longest_prefix_wins() {
        let mounts = mounts();
        assert_eq!(find_mount(mounts, "/disk").unwrap().prefix, "/disk");
        assert_eq!(find_mount(mounts, "/disk2").unwrap().prefix, "/disk2");
        assert_eq!(find_mount(mounts, "/disk/x").unwrap().prefix, "/disk");
        assert_eq!(find_mount(mounts, "/mnt/usb/x").unwrap().prefix, "/mnt/usb");
        assert!(find_mount(mounts, "/diskx").is_none());
        assert!(find_mount(mounts, "/home/x").is_none());
        assert!(find_mount(mounts, "/").is_none());
    }

    #[test]
    fn mount_children_lists_implied_directories() {
        let mounts = mounts();
        assert_eq!(mount_children(mounts, "/"), vec!["disk", "disk2", "mnt"]);
        assert_eq!(mount_children(mounts, "/mnt"), vec!["usb"]);
        assert!(mount_children(mounts, "/disk").is_empty());
        assert!(mount_children(mounts, "/home").is_empty());
    }

    #[test]
    fn mount_dir_covers_mount_points_and_parents() {
        let mounts = mounts();
        assert!(is_mount_dir(mounts, "/"));
        assert!(is_mount_dir(mounts, "/disk"));
        assert!(is_mount_dir(mounts, "/mnt"));
        assert!(is_mount_dir(mounts, "/mnt/usb"));
        assert!(!is_mount_dir(mounts, "/disk/x"));
        assert!(!is_mount_dir(mounts, "/home"));
    }

    #[test]
    fn static_mount_table_can_be_used_directly() {
        let mounts: &'static [Mount] = &STATIC_MOUNTS;
        assert_eq!(find_mount(mounts, "/disk/x").unwrap().prefix, "/disk");
        assert!(find_mount(mounts, "/home").is_none());
    }

    #[test]
    fn error_texts_are_ascii_and_german() {
        for error in [
            MountError::NotFound,
            MountError::Exists,
            MountError::NotADirectory,
            MountError::IsADirectory,
            MountError::ReadOnly,
            MountError::NoSpace,
            MountError::Io,
            MountError::Unsupported,
        ] {
            assert!(error.as_str().is_ascii(), "{}", error.as_str());
        }
        assert_eq!(MountError::ReadOnly.as_str(), "read-only filesystem");
    }

    /// A mount that implements nothing must report `Unsupported` instead of
    /// pretending that the write operations succeeded. A silent `Ok(())` made
    /// `mkdir` look successful while nothing happened.
    #[test]
    fn unimplemented_mount_operations_report_errors() {
        let fs = DummyFs;
        assert_eq!(fs.write("/disk/x", b"data"), Err(MountError::Unsupported));
        assert_eq!(fs.mkdir("/disk/x"), Err(MountError::Unsupported));
        assert_eq!(fs.remove("/disk/x"), Err(MountError::Unsupported));
    }
}
