//! Path normalisation shared by every filesystem in this crate.
#![allow(dead_code)]
//!
//! A normalised path is absolute, starts with `/`, contains no empty
//! components, no `.` and no `..` component, and has no trailing slash (the
//! root is exactly `/`). `..` never climbs above the root: the root is its own
//! parent, exactly like on Linux. NUL bytes, empty input and overly long paths
//! are rejected instead of being clamped silently.
//!
//! All functions are allocation based (`alloc`) and never panic, not even for
//! malformed input.

use alloc::string::String;
use alloc::vec::Vec;

use crate::support::Errno;

/// Maximum length of a normalised path in bytes (`PATH_MAX` on Linux is 4096,
/// including the terminating NUL; keep the same bound).
pub const MAX_PATH: usize = 4096;

/// `true` when `path` starts with `/`.
pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// Normalise `path` against the root directory.
///
/// Relative paths are interpreted relative to `/`; callers that have a
/// working directory should use [`join`]. The empty path is rejected with
/// [`Errno::NoEnt`] (an empty path never names anything), a NUL byte or an
/// over-long path with [`Errno::Inval`].
pub fn normalize(path: &str) -> Result<String, Errno> {
    normalize_inner("", path)
}

/// Normalise `path` against `cwd` and return an absolute path.
///
/// An absolute `path` ignores `cwd`. An empty `path` resolves to `cwd`. A
/// `cwd` that is not absolute is treated as `/`, so a broken working directory
/// can never escape the root or make every lookup fail.
pub fn join(cwd: &str, path: &str) -> Result<String, Errno> {
    if path.is_empty() {
        return normalize_cwd(cwd);
    }
    if path.starts_with('/') {
        normalize_inner("", path)
    } else {
        normalize_cwd(cwd).and_then(|base| normalize_inner(&base, path))
    }
}

/// Parent directory of a normalised path (`None` for the root).
pub fn parent(path: &str) -> Option<&str> {
    if path == "/" || !path.starts_with('/') {
        return None;
    }
    match path.rfind('/') {
        Some(0) => Some("/"),
        Some(index) => Some(&path[..index]),
        None => None,
    }
}

/// Final component of a normalised path (`None` for the root and for `/`).
pub fn file_name(path: &str) -> Option<&str> {
    parent(path)
        .and_then(|_| path.rsplit('/').next())
        .filter(|n| !n.is_empty())
}

fn normalize_cwd(cwd: &str) -> Result<String, Errno> {
    if cwd.starts_with('/') {
        normalize_inner("", cwd)
    } else {
        normalize_inner("", "/")
    }
}

fn normalize_inner(base: &str, path: &str) -> Result<String, Errno> {
    if path.is_empty() {
        return Err(Errno::NoEnt);
    }
    if path.as_bytes().contains(&0) {
        return Err(Errno::Inval);
    }
    if path.len() > MAX_PATH {
        return Err(Errno::Inval);
    }

    let mut components: Vec<&str> = Vec::new();
    let mut length = 1usize; // leading '/'
    let base = if base == "/" { "" } else { base };
    for part in base.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                if let Some(component) = components.pop() {
                    length = length.saturating_sub(component.len() + 1);
                }
            }
            other => {
                length = length.saturating_add(other.len() + 1);
                if length > MAX_PATH {
                    return Err(Errno::Inval);
                }
                components.push(other);
            }
        }
    }

    if components.is_empty() {
        return Ok(String::from("/"));
    }
    let mut out = String::with_capacity(length);
    for component in components {
        out.push('/');
        out.push_str(component);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_slashes_and_dots() {
        assert_eq!(normalize("//").unwrap(), "/");
        assert_eq!(normalize("/").unwrap(), "/");
        assert_eq!(normalize("/bin//ls/").unwrap(), "/bin/ls");
        assert_eq!(normalize("a/./b").unwrap(), "/a/b");
        assert_eq!(normalize("bin/").unwrap(), "/bin");
    }

    #[test]
    fn dotdot_stays_at_root() {
        assert_eq!(normalize("..").unwrap(), "/");
        assert_eq!(normalize("/../..").unwrap(), "/");
        assert_eq!(normalize("/a/../../b").unwrap(), "/b");
        assert_eq!(normalize("../../etc/passwd").unwrap(), "/etc/passwd");
    }

    #[test]
    fn join_uses_cwd() {
        assert_eq!(
            join("/home/user", "notes.txt").unwrap(),
            "/home/user/notes.txt"
        );
        assert_eq!(join("/home/user", "../bin").unwrap(), "/home/bin");
        assert_eq!(join("/home/user", "/etc").unwrap(), "/etc");
        assert_eq!(join("/home/user", "").unwrap(), "/home/user");
        assert_eq!(join("", "../../x").unwrap(), "/x");
    }

    #[test]
    fn rejects_invalid_paths() {
        assert_eq!(normalize("").unwrap_err(), Errno::NoEnt);
        assert_eq!(normalize("a\0b").unwrap_err(), Errno::Inval);
        let huge = "a/".repeat(MAX_PATH);
        assert_eq!(normalize(&huge).unwrap_err(), Errno::Inval);
    }

    #[test]
    fn parent_and_file_name() {
        assert_eq!(parent("/"), None);
        assert_eq!(parent("/bin"), Some("/"));
        assert_eq!(parent("/bin/ls"), Some("/bin"));
        assert_eq!(file_name("/bin/ls"), Some("ls"));
        assert_eq!(file_name("/"), None);
        assert_eq!(file_name("/bin"), Some("bin"));
    }
}
