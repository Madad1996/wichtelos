//! Host tests for the VFS facade, devfs and the file descriptor table.
//!
//! Everything runs against [`RamFs`] and a mock console, so the tests exercise
//! exactly the code the syscall layer will call on the kernel side.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use rkos_vfs::{
    shared_console, Errno, FileTable, FileTableState, Key, RamFs, SharedConsole, Termios, TextIo,
    Tty, Vfs, ECHO, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY, PIPE_CAPACITY, SEEK_CUR, SEEK_SET,
    S_IFCHR, S_IFIFO, S_IFMT, S_IFREG, TCGETS, TCSETS,
};

// ---------------------------------------------------------------------------
// Mock console
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Keys(Rc<RefCell<VecDeque<Key>>>);

impl Keys {
    fn push(&self, key: Key) {
        self.0.borrow_mut().push_back(key);
    }
}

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

fn console() -> (SharedConsole, Keys, Rc<RefCell<Vec<u8>>>) {
    let keys = Keys::default();
    let out = Rc::new(RefCell::new(Vec::new()));
    let tty = Tty::nonblocking(Box::new(MockIo {
        keys: keys.clone(),
        out: out.clone(),
    }));
    (shared_console(tty), keys, out)
}

// ---------------------------------------------------------------------------
// Setup
// ---------------------------------------------------------------------------

fn ram_vfs() -> Vfs<'static> {
    let mut ram = RamFs::new();
    ram.make_dir("/etc", 0o755).unwrap();
    ram.put_file("/hello", b"hello world").unwrap();
    ram.make_dir("/dir", 0o755).unwrap();
    ram.put_file("/dir/a", b"a").unwrap();
    ram.put_file("/dir/b", b"bb").unwrap();

    let mut vfs = Vfs::new();
    vfs.mount("/", Arc::new(ram)).unwrap();
    vfs.mount_tmpfs().unwrap();
    vfs.mount_devfs().unwrap();
    vfs
}

fn table() -> (FileTableState<'static>, Keys, Rc<RefCell<Vec<u8>>>) {
    let (console, keys, out) = console();
    let vfs = ram_vfs();
    (FileTableState::with_console(vfs, console), keys, out)
}

fn output(out: &Rc<RefCell<Vec<u8>>>) -> String {
    String::from_utf8(out.borrow().clone()).unwrap()
}

// ---------------------------------------------------------------------------
// Standard descriptors and console
// ---------------------------------------------------------------------------

#[test]
fn fds_zero_to_two_are_the_console() {
    let (mut table, _keys, out) = table();
    assert_eq!(table.open_count(), 3);

    for fd in 0..3 {
        assert!(table.is_open(fd));
        let file = table.fd(fd).unwrap();
        assert!(file.is_tty());
        let stat = file.stat();
        assert_eq!(stat.mode & S_IFMT, S_IFCHR);
        assert!(!stat.is_dir);
    }
    assert_eq!(table.fd(3).err(), Some(Errno::BadF));

    assert_eq!(table.fd(1).unwrap().write(b"stdout").unwrap(), 6);
    assert_eq!(table.fd(2).unwrap().write(b"stderr").unwrap(), 6);
    assert_eq!(output(&out), "stdoutstderr");
    assert_eq!(
        table.fd(1).unwrap().read(&mut [0u8; 4]),
        Err(Errno::BadF),
        "stdout is write-only"
    );

    // Typing on the console makes stdin readable.
    // (The keys handle is returned by `table()` and reused below.)
}

#[test]
fn stdin_reads_completed_console_lines() {
    let (mut table, keys, _out) = table();
    keys.push(Key::Char('o'));
    keys.push(Key::Char('k'));
    keys.push(Key::Enter);

    let mut buf = [0u8; 8];
    let written = table.fd(0).unwrap().read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"ok\n");

    keys.push(Key::CtrlD);
    assert_eq!(table.fd(0).unwrap().read(&mut buf).unwrap(), 0, "EOF");
}

#[test]
fn console_ioctl_can_read_and_write_termios() {
    let (mut table, _keys, _out) = table();
    let mut bytes = [0u8; Termios::SIZE];
    table.ioctl(0, TCGETS, &mut bytes).unwrap();
    let default = Termios::from_bytes(&bytes).unwrap();

    let mut changed = default;
    changed.c_lflag &= !rkos_vfs::ECHO;
    changed.c_iflag = 0;
    table.ioctl(0, TCSETS, &mut changed.to_bytes()).unwrap();

    let mut readback = [0u8; Termios::SIZE];
    table.ioctl(0, TCGETS, &mut readback).unwrap();
    assert_eq!(Termios::from_bytes(&readback).unwrap(), changed);

    let file = table.open("/hello", O_RDONLY, 0).unwrap();
    assert_eq!(
        table.ioctl(file, TCGETS, &mut bytes),
        Err(Errno::NotTy),
        "regular files are not terminals"
    );
    assert_eq!(table.ioctl(9999, TCGETS, &mut bytes), Err(Errno::BadF));
}

// ---------------------------------------------------------------------------
// open / read / close
// ---------------------------------------------------------------------------

#[test]
fn opens_reads_and_closes_regular_files() {
    let (mut table, _keys, _out) = table();
    let fd = table.open("/hello", O_RDONLY, 0).unwrap();
    assert_eq!(fd, 3);

    let mut buf = [0u8; 5];
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf, b"hello");
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf, b" worl");
    assert_eq!(table.fd(fd).unwrap().seek(0, SEEK_SET).unwrap(), 0);
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf, b"hello");

    let stat = table.fd(fd).unwrap().stat();
    assert_eq!(stat.mode & S_IFMT, S_IFREG);
    assert_eq!(stat.size, 11);

    table.close(fd).unwrap();
    assert!(!table.is_open(fd));
    assert_eq!(table.fd(fd).err(), Some(Errno::BadF));
    assert_eq!(table.close(fd), Err(Errno::BadF));
}

#[test]
fn write_access_to_regular_files_is_read_only() {
    let (mut table, _keys, _out) = table();
    assert_eq!(table.open("/hello", O_WRONLY, 0).err(), Some(Errno::Rofs));
    assert_eq!(table.open("/hello", O_RDWR, 0).err(), Some(Errno::Rofs));
    assert_eq!(
        table.open("/hello", O_RDONLY | O_TRUNC, 0).err(),
        Some(Errno::Rofs)
    );
    assert_eq!(
        table.open("/missing", O_RDONLY, 0).err(),
        Some(Errno::NoEnt)
    );
    assert_eq!(table.open("", O_RDONLY, 0).err(), Some(Errno::NoEnt));
    assert_eq!(table.open("/dir", O_WRONLY, 0).err(), Some(Errno::IsDir));
}

#[test]
fn open_descriptors_are_reused_after_close() {
    let (mut table, _keys, _out) = table();
    let first = table.open("/hello", O_RDONLY, 0).unwrap();
    let second = table.open("/dir/a", O_RDONLY, 0).unwrap();
    assert_eq!((first, second), (3, 4));
    table.close(first).unwrap();
    let third = table.open("/dir/b", O_RDONLY, 0).unwrap();
    assert_eq!(third, 3, "lowest free descriptor above 2 is reused");
}

// ---------------------------------------------------------------------------
// dup / dup2
// ---------------------------------------------------------------------------

#[test]
fn dup_shares_the_file_offset() {
    let (mut table, _keys, _out) = table();
    let fd = table.open("/hello", O_RDONLY, 0).unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(table.fd(fd).unwrap().read(&mut byte).unwrap(), 1);
    assert_eq!(&byte, b"h");

    let duplicate = table.dup(fd).unwrap();
    assert_eq!(duplicate, fd + 1);
    let mut buf = [0u8; 4];
    assert_eq!(table.fd(duplicate).unwrap().read(&mut buf).unwrap(), 4);
    assert_eq!(&buf, b"ello");

    // Both descriptors see the same offset: " " follows in the original fd.
    assert_eq!(table.fd(fd).unwrap().read(&mut buf[..1]).unwrap(), 1);
    assert_eq!(&buf[..1], b" ");

    table.close(fd).unwrap();
    let mut rest = [0u8; 16];
    let written = table.fd(duplicate).unwrap().read(&mut rest).unwrap();
    assert_eq!(&rest[..written], b"world");
    assert_eq!(table.fd(duplicate).unwrap().read(&mut rest).unwrap(), 0);
    assert_eq!(table.dup(999).err(), Some(Errno::BadF));
}

#[test]
fn dup2_replaces_a_descriptor_and_returns_the_target() {
    let (mut table, _keys, _out) = table();
    let hello = table.open("/hello", O_RDONLY, 0).unwrap();
    let a = table.open("/dir/a", O_RDONLY, 0).unwrap();

    assert_eq!(table.dup2(hello, 10).unwrap(), 10);
    let mut byte = [0u8; 1];
    assert_eq!(table.fd(10).unwrap().read(&mut byte).unwrap(), 1);
    assert_eq!(&byte, b"h");
    // The duplicated description shares the offset with `hello`.
    assert_eq!(table.fd(hello).unwrap().read(&mut byte).unwrap(), 1);
    assert_eq!(&byte, b"e");

    // dup2 onto an existing descriptor replaces it.
    assert_eq!(table.dup2(a, hello).unwrap(), hello);
    assert_eq!(table.fd(hello).unwrap().read(&mut byte).unwrap(), 1);
    assert_eq!(&byte, b"a");
    assert_eq!(table.dup2(a, a).unwrap(), a);
    assert_eq!(table.dup2(999, 5).err(), Some(Errno::BadF));
    assert_eq!(table.dup2(a, -1).err(), Some(Errno::BadF));

    // dup2 can replace stdout without closing the console first.
    assert_eq!(table.dup2(a, 1).unwrap(), 1);
    assert!(!table.fd(1).unwrap().is_tty());
}

// ---------------------------------------------------------------------------
// Directory descriptors
// ---------------------------------------------------------------------------

#[test]
fn directory_descriptors_serve_getdents64_records() {
    let (mut table, _keys, _out) = table();
    let fd = table.open("/", O_RDONLY, 0).unwrap();
    assert!(table.fd(fd).unwrap().stat().is_dir);

    let mut buf = [0u8; 1024];
    let written = table.readdir(fd, &mut buf).unwrap();
    let names = dirent_names(&buf[..written]);
    assert_eq!(names, [".", "..", "dir", "etc", "hello"]);
    assert_eq!(table.readdir(fd, &mut buf).unwrap(), 0);

    table.fd(fd).unwrap().seek(0, SEEK_SET).unwrap();
    assert!(table.readdir(fd, &mut buf).unwrap() > 0);

    let file = table.open("/hello", O_RDONLY, 0).unwrap();
    assert_eq!(table.readdir(file, &mut buf), Err(Errno::NotDir));
    assert_eq!(table.readdir(999, &mut buf), Err(Errno::BadF));
}

#[test]
fn readdir_uses_the_smallest_record_buffer() {
    let (mut table, _keys, _out) = table();
    let fd = table.open("/", O_RDONLY, 0).unwrap();
    let mut tiny = [0u8; 8];
    assert_eq!(table.readdir(fd, &mut tiny), Err(Errno::Inval));
    // A buffer holding exactly one record works.
    let mut one = [0u8; 24];
    assert!(table.readdir(fd, &mut one).unwrap() > 0);
}

// ---------------------------------------------------------------------------
// devfs, tmpfs and mount points
// ---------------------------------------------------------------------------

#[test]
fn mount_points_and_stat() {
    let vfs = ram_vfs();
    assert_eq!(vfs.mount_points(), ["/", "/dev", "/run", "/tmp"]);
    assert!(vfs.is_dir("/"));
    assert!(vfs.is_dir("/dev"));
    assert!(vfs.is_dir("/tmp"));
    assert!(vfs.is_file("/hello"));
    assert!(!vfs.exists("/nope"));
    assert_eq!(vfs.read_file("/hello").unwrap(), b"hello world");
    assert_eq!(vfs.read_file("/").err(), Some(Errno::IsDir));

    let stat = vfs.stat("/dev/console").unwrap();
    assert_eq!(stat.mode & S_IFMT, S_IFCHR);
    assert_eq!(stat.size, 0);
    let stat = vfs.stat("/hello").unwrap();
    assert_eq!(stat.mode & S_IFMT, S_IFREG);

    // Relative paths resolve against an explicit cwd.
    assert_eq!(vfs.stat_at("/", "hello").unwrap().size, 11);
    assert_eq!(vfs.read_file_at("/tmp", "/hello").unwrap(), b"hello world");
    let mut file = vfs.open_at("/etc", "../hello", O_RDONLY).unwrap();
    let mut buf = [0u8; 5];
    assert_eq!(file.read(&mut buf).unwrap(), 5);
}

#[test]
fn dev_null_and_console() {
    let (mut table, keys, out) = table();

    let null = table.open("/dev/null", O_RDWR, 0).unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(table.fd(null).unwrap().read(&mut buf).unwrap(), 0);
    assert_eq!(table.fd(null).unwrap().write(b"discarded").unwrap(), 9);
    assert_eq!(table.fd(null).unwrap().seek(0, SEEK_SET).unwrap(), 0);
    assert_eq!(output(&out), "", "writes to /dev/null are dropped");

    keys.push(Key::Char('x'));
    keys.push(Key::Enter);
    let dev_console = table.open("/dev/console", O_RDWR, 0).unwrap();
    assert!(table.fd(dev_console).unwrap().is_tty());
    let written = table.fd(dev_console).unwrap().read(&mut buf).unwrap();
    assert_eq!(&buf[..written], b"x\n");
    assert_eq!(
        table.fd(dev_console).unwrap().write(b"to console").unwrap(),
        10
    );
    assert_eq!(output(&out), "x\r\nto console");

    let tty = table.open("/dev/tty", O_RDONLY, 0).unwrap();
    assert!(table.fd(tty).unwrap().is_tty());
    assert_eq!(
        table.fd(tty).unwrap().read(&mut buf),
        Err(Errno::Again),
        "non-blocking console without pending input"
    );

    let dir = table.open("/dev", O_RDONLY, 0).unwrap();
    let mut records = [0u8; 512];
    let written = table.readdir(dir, &mut records).unwrap();
    assert_eq!(
        dirent_names(&records[..written]),
        [".", "..", "console", "null", "tty", "fb0", "input0", "rtc", "kmsg"]
    );
}

#[test]
fn console_less_devfs_fails_with_enodev() {
    let mut vfs = Vfs::new();
    vfs.mount_devfs().unwrap();
    assert_eq!(vfs.open("/dev/console", O_RDONLY).err(), Some(Errno::NoDev));
    let null = vfs.open("/dev/null", O_RDONLY).unwrap();
    assert_eq!(null.stat().mode & S_IFMT, S_IFCHR);

    let mut table = FileTableState::new(vfs);
    assert!(table.fd(0).unwrap().is_tty());
    assert_eq!(table.fd(0).unwrap().read(&mut [0u8; 4]), Err(Errno::NoDev));
}

// ---------------------------------------------------------------------------
// Read-only RKPK package mounted through the VFS
// ---------------------------------------------------------------------------

#[test]
fn package_is_read_only_through_the_vfs() {
    let image = rkos_pkg::build(&[rkos_pkg::BuildEntry::executable(
        "/system/start",
        b"\x7fELF-start",
    )])
    .unwrap();
    let pkg = rkos_pkg::Pkg::open(&image).unwrap();
    let mut vfs = Vfs::empty();
    vfs.mount("/", Arc::new(rkos_vfs::PkgFs::new(pkg))).unwrap();
    vfs.mount_tmpfs().unwrap();
    vfs.mount_devfs().unwrap();

    assert!(vfs.is_file("/system/start"));
    assert_eq!(vfs.read_file("/system/start").unwrap(), b"\x7fELF-start");
    assert_eq!(vfs.open("/system/start", O_WRONLY).err(), Some(Errno::Rofs));

    let (console, _keys, _out) = console();
    let mut table = FileTableState::with_console(vfs, console);
    let fd = table.open("/system/start", O_RDONLY, 0).unwrap();
    let mut buf = [0u8; 4];
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 4);
    assert_eq!(&buf, b"\x7fELF");

    let dir = table.open("/system", O_RDONLY, 0).unwrap();
    let mut records = [0u8; 256];
    let written = table.readdir(dir, &mut records).unwrap();
    assert_eq!(dirent_names(&records[..written]), [".", "..", "start"]);
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn dirent_names(buf: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut at = 0usize;
    while at + 19 <= buf.len() {
        let reclen = u16::from_le_bytes([buf[at + 16], buf[at + 17]]) as usize;
        assert!(reclen > 19 && reclen.is_multiple_of(8));
        let end = buf[at + 19..at + reclen]
            .iter()
            .position(|&byte| byte == 0)
            .map(|index| at + 19 + index)
            .unwrap();
        names.push(String::from_utf8(buf[at + 19..end].to_vec()).unwrap());
        at += reclen;
    }
    assert_eq!(at, buf.len(), "records must fill the buffer");
    names
}

/// One-file ustar archive (`/bin/busybox`), enough to exercise the mount path.
// ---------------------------------------------------------------------------
// Trait-level getdents64 / ioctl / pipe (what the syscall layer sees)
// ---------------------------------------------------------------------------

#[test]
fn getdents64_and_termios_ioctl_through_dyn_filetable() {
    let (mut table, _keys, _out) = table();
    let file_fd = table.open("/hello", O_RDONLY, 0).unwrap();
    let dir_fd = table.open("/", O_RDONLY, 0).unwrap();
    let small_dir_fd = table.open("/", O_RDONLY, 0).unwrap();

    let dynamic: &mut dyn FileTable = &mut table;

    // getdents64: "."/".." plus the files of the root ramfs.
    let mut records = [0u8; 1024];
    let written = dynamic.readdir(dir_fd, &mut records).unwrap();
    assert_eq!(
        dirent_names(&records[..written]),
        [".", "..", "dir", "etc", "hello"]
    );
    // Too small for one record -> EINVAL (cursor stays put), end -> 0.
    assert_eq!(
        dynamic.readdir(small_dir_fd, &mut [0u8; 8]),
        Err(Errno::Inval)
    );
    assert!(dynamic.readdir(small_dir_fd, &mut records).unwrap() > 0);
    assert_eq!(dynamic.readdir(small_dir_fd, &mut records).unwrap(), 0);
    assert_eq!(dynamic.readdir(dir_fd, &mut records).unwrap(), 0);

    // TCGETS fills a kernel-side termios buffer (36 bytes).
    let mut termios = [0u8; Termios::SIZE];
    dynamic
        .ioctl(0, TCGETS, termios.as_mut_ptr() as u64)
        .unwrap();
    assert_eq!(Termios::from_bytes(&termios), Some(Termios::default_tty()));

    // TCSETS reads the buffer, TCGETS returns the stored copy.
    let mut changed = Termios::default_tty();
    changed.c_lflag &= !ECHO;
    let changed_bytes = changed.to_bytes();
    dynamic
        .ioctl(0, TCSETS, changed_bytes.as_ptr() as u64)
        .unwrap();
    dynamic
        .ioctl(0, TCGETS, termios.as_mut_ptr() as u64)
        .unwrap();
    assert_eq!(Termios::from_bytes(&termios).unwrap(), changed);

    // Unknown request, non-terminal descriptor, bad fd, null buffer.
    assert_eq!(dynamic.ioctl(0, 0x1234, 0), Err(Errno::NotTy));
    assert_eq!(
        dynamic.ioctl(file_fd, TCGETS, termios.as_mut_ptr() as u64),
        Err(Errno::NotTy)
    );
    assert_eq!(
        dynamic.ioctl(999, TCGETS, termios.as_mut_ptr() as u64),
        Err(Errno::BadF)
    );
    assert_eq!(dynamic.ioctl(0, TCGETS, 0), Err(Errno::Fault));
}

#[test]
fn pipe_roundtrip_and_end_of_file() {
    let (mut table, _keys, _out) = table();
    let (read_fd, write_fd) = table.pipe().unwrap();
    assert_eq!((read_fd, write_fd), (3, 4));

    assert_eq!(table.fd(write_fd).unwrap().write(b"hello").unwrap(), 5);
    let mut buf = [0u8; 8];
    assert_eq!(table.fd(read_fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf[..5], b"hello");
    assert_eq!(
        table.fd(read_fd).unwrap().read(&mut buf),
        Err(Errno::Again),
        "empty pipe with a live writer"
    );

    // The read end only sees EOF after the last write descriptor is gone.
    let extra_writer = table.dup(write_fd).unwrap();
    table.close(write_fd).unwrap();
    assert_eq!(table.fd(read_fd).unwrap().read(&mut buf), Err(Errno::Again));
    table.close(extra_writer).unwrap();
    assert_eq!(table.fd(read_fd).unwrap().read(&mut buf).unwrap(), 0);

    // Data queued before the writer closes is still readable.
    let (r2, w2) = table.pipe().unwrap();
    table.fd(w2).unwrap().write(b"late").unwrap();
    table.close(w2).unwrap();
    assert_eq!(table.fd(r2).unwrap().read(&mut buf).unwrap(), 4);
    assert_eq!(&buf[..4], b"late");
    assert_eq!(table.fd(r2).unwrap().read(&mut buf).unwrap(), 0);

    // EPIPE after the read end closed, ESPIPE for seek, FIFO metadata.
    let (r3, w3) = table.pipe().unwrap();
    table.close(r3).unwrap();
    assert_eq!(table.fd(w3).unwrap().write(b"x"), Err(Errno::Pipe));
    assert_eq!(table.fd(w3).unwrap().seek(0, SEEK_SET), Err(Errno::SPipe));
    assert_eq!(table.fd(r3).err(), Some(Errno::BadF));

    let (r4, _w4) = table.pipe().unwrap();
    let stat = table.fd(r4).unwrap().stat();
    assert_eq!(stat.mode & S_IFMT, S_IFIFO);
    assert!(!stat.is_dir);
}

#[test]
fn pipe_capacity_is_bounded_and_drains() {
    let (mut table, _keys, _out) = table();
    let (read_fd, write_fd) = table.pipe().unwrap();
    let chunk = vec![0x55u8; PIPE_CAPACITY];
    assert_eq!(
        table.fd(write_fd).unwrap().write(&chunk).unwrap(),
        PIPE_CAPACITY
    );
    assert_eq!(
        table.fd(write_fd).unwrap().write(b"x"),
        Err(Errno::Again),
        "pipe buffer is full"
    );

    let mut drop = [0u8; 1024];
    assert_eq!(table.fd(read_fd).unwrap().read(&mut drop).unwrap(), 1024);
    assert_eq!(table.fd(write_fd).unwrap().write(b"x").unwrap(), 1);
}

#[test]
fn pipe_via_dyn_filetable() {
    let (mut table, _keys, _out) = table();
    let dynamic: &mut dyn FileTable = &mut table;
    let (read_fd, write_fd) = dynamic.pipe().unwrap();
    assert_eq!(dynamic.fd(write_fd).unwrap().write(b"trait").unwrap(), 5);
    let mut buf = [0u8; 8];
    assert_eq!(dynamic.fd(read_fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf[..5], b"trait");
}

#[test]
fn reset_user_fds_closes_files_sockets_and_memfds() {
    let (mut table, _keys, _out) = table();
    let file = table.open("/hello", O_RDONLY, 0).unwrap();
    let memfd = table.memfd_create("surface", 0).unwrap();
    let listener = table.socket(1, 5, 0).unwrap(); // AF_UNIX, SOCK_SEQPACKET
    table.bind(listener, "/run/de.sock").unwrap();
    assert!(table.open_count() > 3);

    table.reset_user_fds();

    // Only the three console descriptors survive; every user fd is gone.
    assert_eq!(table.open_count(), 3);
    for fd in [file, memfd, listener] {
        assert_eq!(table.fd(fd).err(), Some(Errno::BadF), "fd {fd} survived");
    }
    // The `/run/de.sock` binding is gone too, so the fresh desktop can bind
    // the same path again.
    let listener = table.socket(1, 5, 0).unwrap();
    assert_eq!(table.bind(listener, "/run/de.sock"), Ok(()));

    // The memfd arena is reusable after the reset (all memfds are closed).
    rkos_vfs::reset_shm_arena();
    let memfd = table.memfd_create("surface2", 0).unwrap();
    assert_eq!(table.ftruncate(memfd, 4096), Ok(()));
}

// ---------------------------------------------------------------------------
// Last-block boundary (live "one block missing" regression)
// ---------------------------------------------------------------------------

/// Read a 256 KiB file in 1 KiB chunks. The block at `size - 1024` must be
/// returned in full and the *next* read (offset `size`) is the only EOF read.
/// The descriptor offset must have advanced by exactly the bytes returned, so
/// a scheduler retry can never silently skip the last block.
#[test]
fn read_returns_the_last_block_before_eof() {
    let size = 262_144usize;
    let data: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
    let mut ram = RamFs::new();
    ram.put_file("/rom", &data).unwrap();
    let mut vfs = Vfs::new();
    vfs.mount("/", Arc::new(ram)).unwrap();
    let (console, _keys, _out) = console();
    let mut table = FileTableState::with_console(vfs, console);

    let fd = table.open("/rom", O_RDONLY, 0).unwrap();
    let mut buf = [0u8; 1024];
    let mut total = 0usize;
    loop {
        let read = table.fd(fd).unwrap().read(&mut buf).unwrap();
        if read == 0 {
            break;
        }
        assert_eq!(read, 1024, "only the final read may be short/zero");
        assert_eq!(&buf[..read], &data[total..total + read]);
        total += read;
    }
    assert_eq!(total, size);
    assert_eq!(table.fd(fd).unwrap().seek(0, SEEK_CUR).unwrap(), size as u64);

    // Direct read at the boundary (`off == size - chunk`) is a full block.
    table
        .fd(fd)
        .unwrap()
        .seek((size - 1024) as i64, SEEK_SET)
        .unwrap();
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 1024);
    assert_eq!(&buf[..], &data[size - 1024..]);
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 0);
}
