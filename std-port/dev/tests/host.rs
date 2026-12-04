#![feature(io_error_more)]

//! Host tests for the rkos `fs` PAL.
//!
//! Every syscall goes through `rkos_sys`'s mock, which is implemented in
//! `src/mock.rs` on top of the host filesystem. The tests therefore exercise
//! the real PAL code (flags, path conversion, dirent parsing, stat decoding,
//! error mapping) against real files.

use std::io::SeekFrom;
use std::path::{Path, PathBuf};

use rkos_fs_pal_dev::io::ErrorKind;
use rkos_fs_pal_dev::mock;
use rkos_fs_pal_dev::sys::pal::rkos::fs::{self, File, OpenOptions};

fn temp_root(name: &str) -> PathBuf {
    mock::install();
    let path = std::env::temp_dir().join(format!(
        "rkos-fs-pal-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn read_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    options
}

fn create_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    options.write(true);
    options.create(true);
    options.truncate(true);
    options
}

#[test]
fn flags_mapping() {
    let mut options = OpenOptions::new();
    assert!(options.open_flags().is_err(), "no access mode must fail");

    options.read(true);
    let flags = options.open_flags().unwrap();
    assert_eq!(flags & 0o3, 0, "O_RDONLY");
    assert_eq!(flags & 0o2000000, 0o2000000, "O_CLOEXEC always set");

    let mut options = OpenOptions::new();
    options.write(true);
    assert_eq!(options.open_flags().unwrap() & 0o3, 1, "O_WRONLY");

    let mut options = OpenOptions::new();
    options.read(true);
    options.write(true);
    assert_eq!(options.open_flags().unwrap() & 0o3, 2, "O_RDWR");

    let mut options = OpenOptions::new();
    options.append(true);
    let flags = options.open_flags().unwrap();
    assert_eq!(flags & 0o3, 1);
    assert_eq!(flags & 0o2000, 0o2000, "O_APPEND");

    let mut options = OpenOptions::new();
    options.read(true);
    options.write(true);
    options.append(true);
    assert_eq!(options.open_flags().unwrap() & 0o3, 2);

    let mut options = OpenOptions::new();
    options.write(true);
    options.create(true);
    options.truncate(true);
    let flags = options.open_flags().unwrap();
    assert_eq!(flags & 0o100, 0o100, "O_CREAT");
    assert_eq!(flags & 0o1000, 0o1000, "O_TRUNC");

    let mut options = OpenOptions::new();
    options.write(true);
    options.create_new(true);
    let flags = options.open_flags().unwrap();
    assert_eq!(flags & 0o100, 0o100, "O_CREAT for create_new");
    assert_eq!(flags & 0o200, 0o200, "O_EXCL for create_new");

    let mut options = OpenOptions::new();
    options.write(true);
    options.create(true);
    options.create_new(true);
    assert_eq!(options.open_flags().unwrap() & 0o200, 0o200);

    let mut options = OpenOptions::new();
    options.read(true);
    options.nofollow(true);
    options.nonblocking(true);
    let flags = options.open_flags().unwrap();
    assert_eq!(flags & 0o400000, 0o400000, "O_NOFOLLOW");
    assert_eq!(flags & 0o4000, 0o4000, "O_NONBLOCK");

    // append + truncate is rejected
    let mut options = OpenOptions::new();
    options.append(true);
    options.truncate(true);
    assert!(options.open_flags().is_err());

    // create without write is rejected
    let mut options = OpenOptions::new();
    options.read(true);
    options.create(true);
    assert!(options.open_flags().is_err());

    // custom flags are masked against O_ACCMODE
    let mut options = OpenOptions::new();
    options.read(true);
    options.custom_flags(0o7777);
    assert_eq!(options.open_flags().unwrap() & 0o3, 0);
}

#[test]
fn errno_kind_mapping() {
    use rkos_fs_pal_dev::sys::pal::rkos::fs::errno_kind;
    assert_eq!(errno_kind(2), ErrorKind::NotFound);
    assert_eq!(errno_kind(13), ErrorKind::PermissionDenied);
    assert_eq!(errno_kind(1), ErrorKind::PermissionDenied);
    assert_eq!(errno_kind(17), ErrorKind::AlreadyExists);
    assert_eq!(errno_kind(20), ErrorKind::NotADirectory);
    assert_eq!(errno_kind(21), ErrorKind::IsADirectory);
    assert_eq!(errno_kind(28), ErrorKind::StorageFull);
    assert_eq!(errno_kind(22), ErrorKind::InvalidInput);
    assert_eq!(errno_kind(38), ErrorKind::Unsupported);
    assert_eq!(errno_kind(39), ErrorKind::DirectoryNotEmpty);
    assert_eq!(errno_kind(30), ErrorKind::ReadOnlyFilesystem);
    assert_eq!(errno_kind(40), ErrorKind::FilesystemLoop);
}

#[test]
fn file_roundtrip() {
    let root = temp_root("roundtrip");
    let path = root.join("x");
    let file = File::open(&path, &create_options()).unwrap();
    assert_eq!(file.write(b"hello rkos").unwrap(), 10);
    file.fsync().unwrap();
    assert_eq!(file.seek(SeekFrom::Start(6)).unwrap(), 6);
    let mut buf = [0u8; 4];
    assert_eq!(file.read(&mut buf).unwrap(), 4);
    assert_eq!(&buf, b"rkos");

    let attr = file.file_attr().unwrap();
    assert_eq!(attr.size(), 10);
    assert!(attr.file_type().is_file());
    assert!(!attr.perm().readonly());

    let dup = file.duplicate().unwrap();
    assert_eq!(dup.seek(SeekFrom::Start(0)).unwrap(), 0);
    let mut all = [0u8; 16];
    let n = dup.read(&mut all).unwrap();
    assert_eq!(&all[..n], b"hello rkos");

    file.truncate(5).unwrap();
    assert_eq!(file.file_attr().unwrap().size(), 5);
    assert_eq!(std::fs::read(&path).unwrap(), b"hello");
}

#[test]
fn open_errors_map_to_kinds() {
    let root = temp_root("errors");
    let missing = root.join("missing");
    let error = File::open(&missing, &read_options()).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);

    // Interior NUL in the path is EINVAL before any syscall runs.
    let bad = Path::new("a\0b");
    let error = File::open(bad, &read_options()).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(22));

    // create_new on an existing file is EEXIST.
    let path = root.join("exists");
    std::fs::write(&path, b"x").unwrap();
    let mut options = OpenOptions::new();
    options.write(true);
    options.create_new(true);
    let error = File::open(&path, &options).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
}

#[test]
fn metadata_and_stat_follow_symlinks() {
    let root = temp_root("stat");
    let target = root.join("target");
    std::fs::write(&target, b"data").unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let stat = fs::stat(&target).unwrap();
    assert_eq!(stat.size(), 4);
    assert!(stat.file_type().is_file());

    let link_stat = fs::lstat(&link).unwrap();
    assert!(link_stat.file_type().is_symlink());
    let followed = fs::stat(&link).unwrap();
    assert!(followed.file_type().is_file());

    assert_eq!(fs::readlink(&link).unwrap(), target);
    assert!(fs::exists(&target).unwrap());
    assert!(!fs::exists(&root.join("nope")).unwrap());
}

#[test]
fn readdir_parses_all_entries() {
    let root = temp_root("readdir");
    std::fs::write(root.join("alpha"), b"a").unwrap();
    std::fs::create_dir(root.join("beta")).unwrap();
    std::os::unix::fs::symlink("alpha", root.join("gamma")).unwrap();

    let mut names: Vec<String> = fs::readdir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["alpha", "beta", "gamma"]);

    let entries = fs::readdir(&root).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    let beta = entries.iter().find(|e| e.file_name() == "beta").unwrap();
    assert!(beta.file_type().unwrap().is_dir());
    assert_eq!(beta.path(), root.join("beta"));
    assert!(beta.metadata().unwrap().file_type().is_dir());
    let gamma = entries.iter().find(|e| e.file_name() == "gamma").unwrap();
    assert!(gamma.file_type().unwrap().is_symlink());
}

#[test]
fn directory_operations() {
    let root = temp_root("dirops");
    let sub = root.join("sub");
    fs::DirBuilder::new().mkdir(&sub).unwrap();
    assert!(sub.is_dir());

    let file = sub.join("f");
    let handle = File::open(&file, &create_options()).unwrap();
    handle.write(b"one").unwrap();
    drop(handle);

    let renamed = root.join("renamed");
    fs::rename(&file, &renamed).unwrap();
    assert!(!file.exists());
    assert_eq!(std::fs::read(&renamed).unwrap(), b"one");

    let link = root.join("hard");
    fs::link(&renamed, &link).unwrap();
    assert_eq!(std::fs::read(&link).unwrap(), b"one");

    fs::unlink(&link).unwrap();
    fs::unlink(&renamed).unwrap();
    assert!(!renamed.exists());

    let nested = sub.join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("x"), b"x").unwrap();
    fs::remove_dir_all(&sub).unwrap();
    assert!(!sub.exists());
    fs::rmdir(&root).unwrap();
    assert!(!root.exists());
}

#[test]
fn canonicalize_resolves_dot_and_parent() {
    let root = temp_root("canon");
    std::fs::create_dir(root.join("a")).unwrap();
    std::fs::write(root.join("a/x"), b"x").unwrap();
    let messy = root.join("a").join("..").join("a").join(".").join("x");
    let resolved = fs::canonicalize(&messy).unwrap();
    let expected = std::fs::canonicalize(root.join("a/x")).unwrap();
    assert_eq!(resolved, expected);
}

#[test]
fn copy_preserves_content() {
    let root = temp_root("copy");
    let from = root.join("from");
    let to = root.join("to");
    std::fs::write(&from, b"copied bytes").unwrap();
    assert_eq!(fs::copy(&from, &to).unwrap(), 12);
    assert_eq!(std::fs::read(&to).unwrap(), b"copied bytes");
}

#[test]
fn current_dir_roundtrip() {
    let root = temp_root("cwd");
    fs::set_current_dir(&root).unwrap();
    assert_eq!(fs::current_dir().unwrap(), root);
    fs::set_current_dir(Path::new("/")).unwrap();
}
