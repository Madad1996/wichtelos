//! Host tests for the writable [`RamFs`] and the shared [`Fs`] contract.

use rkos_vfs::{FileKind, Fs, RamFs, S_IFDIR, S_IFREG};

#[test]
fn tree_creation_lookup_and_metadata() {
    let mut fs = RamFs::new();
    fs.make_dir("/bin", 0o755).unwrap();
    fs.make_dir("/etc", 0o755).unwrap();
    fs.make_file("/etc/motd", 0o644).unwrap();
    fs.put_file("/etc/motd", b"hello rkos\n").unwrap();
    fs.put_file("/bin/sh", b"ELF").unwrap();

    assert_eq!(fs.node_count(), 5);

    let motd = fs.lookup("/etc/motd").unwrap();
    assert_eq!(fs.file_data(motd).unwrap(), b"hello rkos\n");
    let stat = fs.stat(motd).unwrap();
    assert_eq!(stat.size, 11);
    assert_eq!(stat.mode, S_IFREG | 0o644);
    assert_eq!(stat.nlink, 1);
    assert!(!stat.is_dir);

    let etc = fs.stat(fs.lookup("/etc").unwrap()).unwrap();
    assert!(etc.is_dir);
    assert_eq!(etc.mode, S_IFDIR | 0o755);
    assert_eq!(etc.size, 0);

    assert_eq!(fs.lookup("/etc"), fs.lookup("//etc///"));
    assert_eq!(fs.lookup("/etc/missing"), Err(rkos_vfs::Errno::NoEnt));
    assert_eq!(fs.lookup("/etc/motd/x"), Err(rkos_vfs::Errno::NotDir));
}

#[test]
fn read_honours_offsets_and_sizes() {
    let mut fs = RamFs::new();
    fs.put_file("/data", b"0123456789").unwrap();
    let ino = fs.lookup("/data").unwrap();

    let mut buf = [0u8; 4];
    assert_eq!(fs.read(ino, 0, &mut buf).unwrap(), 4);
    assert_eq!(&buf, b"0123");
    assert_eq!(fs.read(ino, 8, &mut buf).unwrap(), 2);
    assert_eq!(&buf[..2], b"89");
    assert_eq!(fs.read(ino, 10, &mut buf).unwrap(), 0);
    assert_eq!(fs.read(ino, 999, &mut buf).unwrap(), 0);

    // Reading a directory is EISDIR; reading a missing inode is ENOENT.
    let dir = fs.lookup("/").unwrap();
    assert_eq!(fs.read(dir, 0, &mut buf), Err(rkos_vfs::Errno::IsDir));
    assert_eq!(fs.read(12345, 0, &mut buf), Err(rkos_vfs::Errno::NoEnt));
}

#[test]
fn readdir_returns_dot_dotdot_and_children() {
    let mut fs = RamFs::new();
    fs.make_dir("/b", 0o755).unwrap();
    fs.make_dir("/a", 0o755).unwrap();
    fs.put_file("/file", b"x").unwrap();
    let root = fs.lookup("/").unwrap();

    let mut out = [0u8; 512];
    let written = fs.readdir(root, 0, &mut out).unwrap();
    let entries = parse_dirents(&out[..written]);
    let names: Vec<&str> = entries.iter().map(|entry| entry.2.as_str()).collect();
    assert_eq!(names, [".", "..", "a", "b", "file"]);
    assert_eq!(entries[0].0, root);
    assert_eq!(entries[1].0, root, "root's parent is the root");
    assert_eq!(entries[2].1, rkos_vfs::DT_DIR);
    assert_eq!(entries[4].1, rkos_vfs::DT_REG);

    // The cursor in the last record continues where it stopped.
    let next = entries.last().unwrap().3;
    assert_eq!(fs.readdir(root, next, &mut out).unwrap(), 0);

    // A buffer that cannot hold the smallest record is an error.
    let mut tiny = [0u8; 8];
    assert_eq!(fs.readdir(root, 0, &mut tiny), Err(rkos_vfs::Errno::Inval));

    // Listing a non-directory is ENOTDIR.
    let file = fs.lookup("/file").unwrap();
    assert_eq!(fs.readdir(file, 0, &mut out), Err(rkos_vfs::Errno::NotDir));
    assert_eq!(fs.kind(file).unwrap(), FileKind::Regular);
}

#[test]
fn write_append_unlink_and_rmdir() {
    let mut fs = RamFs::new();
    fs.make_dir("/d", 0o700).unwrap();
    fs.put_file("/d/f", b"abc").unwrap();
    assert_eq!(fs.append_file("/d/f", b"def").unwrap(), 3);
    assert_eq!(fs.file_data(fs.lookup("/d/f").unwrap()).unwrap(), b"abcdef");

    assert_eq!(fs.make_dir("/d", 0o755), Err(rkos_vfs::Errno::Exists));
    assert_eq!(fs.remove_dir("/d"), Err(rkos_vfs::Errno::Busy));
    assert_eq!(fs.remove_file("/d"), Err(rkos_vfs::Errno::IsDir));
    assert_eq!(fs.remove_file("/d/missing"), Err(rkos_vfs::Errno::NoEnt));

    fs.remove_file("/d/f").unwrap();
    assert_eq!(fs.lookup("/d/f"), Err(rkos_vfs::Errno::NoEnt));
    fs.remove_dir("/d").unwrap();
    assert_eq!(fs.lookup("/d"), Err(rkos_vfs::Errno::NoEnt));

    fs.put_file("/gap", b"x").unwrap();
    let ino = fs.lookup("/gap").unwrap();
    fs.write_at(ino, 3, b"y").unwrap();
    assert_eq!(fs.file_data(ino).unwrap(), b"x\0\0y");
}

#[test]
fn works_as_trait_object() {
    let mut fs = RamFs::new();
    fs.put_file("/hello", b"world").unwrap();
    let dynamic: &dyn Fs = &fs;
    let ino = dynamic.lookup("/hello").unwrap();
    let mut buf = [0u8; 5];
    assert_eq!(dynamic.read(ino, 0, &mut buf).unwrap(), 5);
    assert_eq!(&buf, b"world");
    assert_eq!(dynamic.root(), rkos_vfs::ROOT_INO);
}

/// Minimal `linux_dirent64` decoder: `(ino, d_type, name, d_off)`.
fn parse_dirents(buf: &[u8]) -> Vec<(u64, u8, String, u64)> {
    let mut entries = Vec::new();
    let mut at = 0usize;
    while at + 19 <= buf.len() {
        let ino = u64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
        let off = u64::from_le_bytes(buf[at + 8..at + 16].try_into().unwrap());
        let reclen = u16::from_le_bytes([buf[at + 16], buf[at + 17]]) as usize;
        let dtype = buf[at + 18];
        assert!(
            reclen >= 20 && reclen.is_multiple_of(8),
            "bad d_reclen {reclen}"
        );
        let name_end = buf[at + 19..at + reclen]
            .iter()
            .position(|&byte| byte == 0)
            .map(|index| at + 19 + index)
            .unwrap();
        let name = String::from_utf8(buf[at + 19..name_end].to_vec()).unwrap();
        entries.push((ino, dtype, name, off));
        at += reclen;
    }
    assert_eq!(at, buf.len(), "records must fill the buffer exactly");
    entries
}
