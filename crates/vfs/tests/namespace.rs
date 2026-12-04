//! Unified namespace, overlay root, TmpFs, path API and FileTable write tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use rkos_pkg::{build, BuildEntry, Pkg};
use rkos_vfs::{
    shared_console, Errno, FileTable, FileTableState, Key, TextIo, Tty, Vfs, O_RDWR, O_TRUNC,
    O_WRONLY, S_IFMT, S_IFREG,
};

fn package_image() -> Vec<u8> {
    build(&[
        BuildEntry::file("/system/start", b"\x7fELF"),
        BuildEntry::file("/system/desktop.elf", b"desktop"),
        BuildEntry::file("/apps/terminal.elf", b"terminal"),
        BuildEntry::file("/etc/motd", b"lower\n"),
        BuildEntry::file("/roms/game.gb", b"ROM"),
        BuildEntry::dir("/home"),
        BuildEntry::dir("/home/user"),
    ])
    .expect("build package")
}

fn names(vfs: &Vfs<'_>, path: &str) -> Vec<String> {
    vfs.list(path)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

#[test]
fn unified_namespace_and_mountpoints() {
    let image = package_image();
    let vfs = Vfs::from_pkg(Pkg::open(&image).unwrap()).unwrap();
    assert_eq!(vfs.mount_points(), ["/", "/dev", "/run", "/tmp"]);

    let root = names(&vfs, "/");
    for expected in ["system", "apps", "etc", "roms", "home", "tmp", "run", "dev"] {
        assert!(
            root.contains(&expected.to_string()),
            "root missing {expected}: {root:?}"
        );
    }

    assert!(vfs.is_dir("/tmp"));
    assert!(vfs.is_dir("/run"));
    assert!(vfs.is_dir("/dev"));
    assert!(vfs.is_file("/system/start"));
    assert_eq!(vfs.read_file("/etc/motd").unwrap(), b"lower\n");

    // TmpFs is writable and independent of the system package.
    vfs.write_file("/tmp/note.txt", b"ram").unwrap();
    assert_eq!(vfs.read_file("/tmp/note.txt").unwrap(), b"ram");
    assert_eq!(vfs.read_file("/tmp/../etc/motd").unwrap(), b"lower\n");
}

#[test]
fn overlay_writes_copy_up_and_whiteouts_lower_files() {
    let image = package_image();
    let lower = Pkg::open(&image).unwrap();
    let vfs = Vfs::from_pkg(Pkg::open(&image).unwrap()).unwrap();

    // Overwrite a lower file: the upper copy wins, the package stays intact.
    vfs.write_file("/etc/motd", b"upper\n").unwrap();
    assert_eq!(vfs.read_file("/etc/motd").unwrap(), b"upper\n");
    assert_eq!(lower.lookup("/etc/motd").unwrap(), b"lower\n");

    // New files and directories land in the upper layer.
    vfs.write_file("/etc/config", b"key=value").unwrap();
    assert_eq!(names(&vfs, "/etc"), ["config", "motd"]);

    // Deleting a lower file uses a whiteout, including after a copy-up.
    vfs.remove("/system/start").unwrap();
    assert_eq!(vfs.stat("/system/start").unwrap_err(), Errno::NoEnt);
    assert!(!names(&vfs, "/system").iter().any(|name| name == "start"));

    // Empty lower directories can be removed too.
    vfs.remove("/home/user").unwrap();
    assert_eq!(vfs.stat("/home/user").unwrap_err(), Errno::NoEnt);
    assert!(names(&vfs, "/home").is_empty());
}

#[test]
fn overlay_rename_copies_up_lower_files() {
    let image = package_image();
    let vfs = Vfs::from_pkg(Pkg::open(&image).unwrap()).unwrap();

    vfs.rename("/etc/motd", "/etc/message").unwrap();
    assert_eq!(vfs.read_file("/etc/message").unwrap(), b"lower\n");
    assert_eq!(vfs.stat("/etc/motd").unwrap_err(), Errno::NoEnt);

    vfs.write_file("/tmp/a", b"a").unwrap();
    vfs.rename("/tmp/a", "/tmp/b").unwrap();
    assert_eq!(vfs.read_file("/tmp/b").unwrap(), b"a");
    assert_eq!(vfs.stat("/tmp/a").unwrap_err(), Errno::NoEnt);

    // Cross-mount rename is EXDEV.
    assert_eq!(vfs.rename("/tmp/b", "/etc/b").unwrap_err(), Errno::Xdev);
}

#[test]
fn tmpfs_persists_until_unmounted() {
    let image = package_image();
    let vfs = Vfs::from_pkg(Pkg::open(&image).unwrap()).unwrap();
    vfs.write_file("/tmp/data", b"persistent-in-ram").unwrap();
    for _ in 0..3 {
        assert_eq!(vfs.read_file("/tmp/data").unwrap(), b"persistent-in-ram");
    }
    vfs.write_file("/run/pid", b"42").unwrap();
    assert_eq!(vfs.read_file("/run/pid").unwrap(), b"42");
}

#[test]
fn path_api_creates_renames_removes_and_fsyncs() {
    let image = package_image();
    let vfs = Vfs::from_pkg(Pkg::open(&image).unwrap()).unwrap();
    vfs.create("/tmp/file", 0o644).unwrap();
    vfs.write_file("/tmp/file", b"hello").unwrap();
    assert_eq!(vfs.read_file("/tmp/file").unwrap(), b"hello");

    vfs.mkdir("/tmp/dir", 0o755).unwrap();
    vfs.rename("/tmp/file", "/tmp/dir/file").unwrap();
    assert_eq!(vfs.read_file("/tmp/dir/file").unwrap(), b"hello");
    assert_eq!(vfs.list("/tmp/dir").unwrap().len(), 1);
    assert_eq!(vfs.fsync("/disk").unwrap_err(), Errno::NoEnt);

    vfs.remove("/tmp/dir/file").unwrap();
    vfs.remove("/tmp/dir").unwrap();
    assert_eq!(vfs.remove("/tmp/dir").unwrap_err(), Errno::NoEnt);
}

#[test]
fn written_files_are_regular_files_with_expected_mode() {
    let image = package_image();
    let vfs = Vfs::from_pkg(Pkg::open(&image).unwrap()).unwrap();
    vfs.write_file("/tmp/x", b"x").unwrap();
    let stat = vfs.stat("/tmp/x").unwrap();
    assert_eq!(stat.mode & S_IFMT, S_IFREG);
    assert_eq!(stat.size, 1);
}

// ---------------------------------------------------------------------------
// FileTable writes and fsync
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Keys(Rc<RefCell<VecDeque<Key>>>);

struct MockIo {
    keys: Keys,
    out: Rc<RefCell<Vec<u8>>>,
}

impl TextIo for MockIo {
    fn write(&mut self, bytes: &[u8]) {
        self.out.borrow_mut().extend_from_slice(bytes);
    }
    fn poll_key(&mut self) -> Option<Key> {
        self.keys.0.borrow_mut().pop_front()
    }
}

fn console() -> rkos_vfs::SharedConsole {
    shared_console(Tty::nonblocking(Box::new(MockIo {
        keys: Keys::default(),
        out: Rc::new(RefCell::new(Vec::new())),
    })))
}

#[test]
fn filetable_supports_create_write_truncate_and_fsync() {
    let image = package_image();
    let mut vfs = Vfs::from_pkg(Pkg::open(&image).unwrap()).unwrap();
    vfs.set_console(console());
    let mut table = FileTableState::new(vfs);

    let fd = table
        .open("/tmp/new.txt", O_RDWR | 0o100 | O_TRUNC, 0o644)
        .unwrap();
    assert_eq!(table.fd(fd).unwrap().write(b"hello").unwrap(), 5);
    table.fsync(fd).unwrap();
    let mut buf = [0u8; 5];
    table.fd(fd).unwrap().seek(0, 0).unwrap();
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf, b"hello");

    // O_APPEND writes at the end.
    let fd2 = table.open("/tmp/new.txt", O_WRONLY | 0o2000, 0).unwrap();
    table.fd(fd2).unwrap().write(b"!").unwrap();
    assert_eq!(table.vfs().read_file("/tmp/new.txt").unwrap(), b"hello!");
}

#[test]
fn terminalfs_adapter_exposes_the_shell_ramfs() {
    use rkos_vfs::{Fs, TerminalFs};
    let fs = TerminalFs::new_empty();
    let ino = fs.create("/home/note", 0o644).unwrap();
    fs.write(ino, 0, b"via adapter").unwrap();
    let mut buf = [0u8; 11];
    assert_eq!(fs.read(ino, 0, &mut buf).unwrap(), 11);
    assert_eq!(&buf, b"via adapter");
    let listing = fs.entries(fs.lookup("/home").unwrap()).unwrap();
    assert!(listing.iter().any(|entry| entry.name == "note"));
}
