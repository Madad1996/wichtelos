//! Host tests for path normalisation.
//!
//! These are the rules every filesystem in the crate relies on: absolute
//! result, collapsed separators, no `.`/`..` components, no escape from `/`
//! and no panic for malformed input.

use rkos_vfs::path::{file_name, is_absolute, join, normalize, parent, MAX_PATH};
use rkos_vfs::Errno;

#[test]
fn normalizes_slashes_dots_and_trailing_slashes() {
    assert_eq!(normalize("/").unwrap(), "/");
    assert_eq!(normalize("//").unwrap(), "/");
    assert_eq!(normalize("///").unwrap(), "/");
    assert_eq!(normalize("/bin/ls").unwrap(), "/bin/ls");
    assert_eq!(normalize("/bin//ls/").unwrap(), "/bin/ls");
    assert_eq!(normalize("/bin/./ls").unwrap(), "/bin/ls");
    assert_eq!(normalize("/bin/../etc/passwd").unwrap(), "/etc/passwd");
    assert_eq!(normalize("a/b").unwrap(), "/a/b", "relative -> root based");
    assert_eq!(normalize(".").unwrap(), "/");
    assert_eq!(normalize("./a").unwrap(), "/a");
}

#[test]
fn dotdot_never_escapes_the_root() {
    assert_eq!(normalize("..").unwrap(), "/");
    assert_eq!(normalize("/..").unwrap(), "/");
    assert_eq!(normalize("/../../etc").unwrap(), "/etc");
    assert_eq!(normalize("/a/../../b/../../c").unwrap(), "/c");
    assert_eq!(normalize("/a/b/../../../..").unwrap(), "/");
}

#[test]
fn join_uses_the_working_directory() {
    assert_eq!(
        join("/home/user", "note.txt").unwrap(),
        "/home/user/note.txt"
    );
    assert_eq!(join("/home/user", "../other").unwrap(), "/home/other");
    assert_eq!(join("/home/user", "../../../etc").unwrap(), "/etc");
    assert_eq!(join("/home/user", "/etc/motd").unwrap(), "/etc/motd");
    assert_eq!(join("/home/user", "").unwrap(), "/home/user");
    assert_eq!(join("/home/user/", "./x").unwrap(), "/home/user/x");
    // A cwd that is not absolute can never leak into the result.
    assert_eq!(join("relative", "x").unwrap(), "/x");
}

#[test]
fn malformed_paths_are_errors_not_panics() {
    assert_eq!(normalize("").unwrap_err(), Errno::NoEnt);
    assert_eq!(normalize("a\0b").unwrap_err(), Errno::Inval);
    assert_eq!(join("/", "x\0y").unwrap_err(), Errno::Inval);

    let long = format!("/{}", "a".repeat(MAX_PATH));
    assert_eq!(normalize(&long).unwrap_err(), Errno::Inval);
    assert_eq!(join("/", &long).unwrap_err(), Errno::Inval);
}

#[test]
fn parent_and_file_name_helpers() {
    assert_eq!(parent("/"), None);
    assert_eq!(parent("/bin"), Some("/"));
    assert_eq!(parent("/bin/ls"), Some("/bin"));
    assert_eq!(parent("relative"), None);
    assert_eq!(file_name("/"), None);
    assert_eq!(file_name("/bin"), Some("bin"));
    assert_eq!(file_name("/bin/ls"), Some("ls"));
    assert!(is_absolute("/x"));
    assert!(!is_absolute("x"));
}
