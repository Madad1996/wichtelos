//! Integration tests for the read-only initramfs overlay in the shell.
//!
//! A mock [`ReadOnlyFs`] stands in for the kernel's initramfs view. The tests
//! exercise the overlay rules: initramfs entries are visible to `ls`, `cat`,
//! `cd` and `ls -l`, writes into that tree are refused, shared directories are
//! merged, and a shell without an initramfs behaves exactly as before.

use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::rofs::ReadOnlyFs;
use rkos_terminal::shell::{Shell, ShellContext};

// ---------------------------------------------------------------------------
// Mock terminal
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockIo {
    out: Vec<u8>,
}

impl TextIo for MockIo {
    fn write(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn poll_key(&mut self) -> Option<Key> {
        None
    }
}

impl MockIo {
    fn text(&self) -> String {
        assert!(self.out.is_ascii(), "output must be ASCII: {:?}", self.out);
        String::from_utf8(self.out.clone()).expect("ASCII is valid UTF-8")
    }
}

// ---------------------------------------------------------------------------
// Mock initramfs
// ---------------------------------------------------------------------------

struct FileEntry {
    path: &'static str,
    content: &'static [u8],
    size: u64,
}

struct MockInitramfs {
    dirs: &'static [&'static str],
    files: &'static [FileEntry],
}

impl MockInitramfs {
    fn file(&self, path: &str) -> Option<&FileEntry> {
        self.files.iter().find(|entry| entry.path == path)
    }
}

/// Parent directory of an absolute path (`/bin/x` -> `/bin`, `/bin` -> `/`).
fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(index) => &path[..index],
    }
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl ReadOnlyFs for MockInitramfs {
    fn is_dir(&self, path: &str) -> bool {
        self.dirs.iter().any(|dir| *dir == path)
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let mut names = Vec::new();
        for path in self.dirs.iter().copied() {
            if path != "/" && parent(path) == dir {
                names.push(String::from(name(path)));
            }
        }
        for entry in self.files {
            if parent(entry.path) == dir {
                names.push(String::from(name(entry.path)));
            }
        }
        names
    }

    fn read<'a>(&'a self, path: &str) -> Option<&'a [u8]> {
        self.file(path).map(|entry| entry.content)
    }

    fn size(&self, path: &str) -> Option<u64> {
        self.file(path).map(|entry| entry.size)
    }
}

static FILES: &[FileEntry] = &[
    FileEntry {
        path: "/bin/busybox",
        content: &[],
        size: 1_152_000,
    },
    FileEntry {
        path: "/bin/hello",
        content: b"hello from initramfs",
        size: 20,
    },
    FileEntry {
        path: "/bin/sh",
        content: b"",
        size: 0,
    },
    FileEntry {
        path: "/etc/passwd",
        content: b"root:x:0:0:root:/root:/bin/sh\n",
        size: 31,
    },
];

static DIRS: &[&str] = &["/", "/bin", "/etc"];

static INITRAMFS: MockInitramfs = MockInitramfs {
    dirs: DIRS,
    files: FILES,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn context(initramfs: bool) -> ShellContext {
    let mut ctx = ShellContext::new(0, String::new());
    if initramfs {
        ctx.initramfs = Some(&INITRAMFS);
    }
    ctx
}

fn shell(initramfs: bool) -> Shell {
    let mut shell = Shell::new(context(initramfs));
    shell.init();
    shell
}

fn run_text(shell: &mut Shell, line: &str) -> String {
    let mut io = MockIo::default();
    shell.execute_line(&mut io, line);
    io.text()
}

// ---------------------------------------------------------------------------
// Reads from the initramfs
// ---------------------------------------------------------------------------

#[test]
fn ls_lists_initramfs_entries() {
    let mut shell = shell(true);
    let out = run_text(&mut shell, "ls /bin");
    assert!(out.contains("busybox"), "missing busybox: {out:?}");
    assert!(out.contains("hello"), "missing hello: {out:?}");
    assert!(out.contains("sh"), "missing sh: {out:?}");
    // Sorted output: busybox, hello, sh.
    assert_eq!(out, "busybox\r\nhello\r\nsh\r\n");
}

#[test]
fn ls_long_shows_initramfs_sizes() {
    let mut shell = shell(true);
    let out = run_text(&mut shell, "ls -l /bin");
    assert!(out.contains("1152000  busybox"), "size missing: {out:?}");
    assert!(out.contains("20  hello"), "size missing: {out:?}");
    assert!(out.contains(" 0  sh"), "size missing: {out:?}");
}

#[test]
fn ls_of_a_single_initramfs_file() {
    let mut shell = shell(true);
    assert_eq!(run_text(&mut shell, "ls /bin/hello"), "hello\r\n");
    assert_eq!(
        run_text(&mut shell, "ls -l /etc/passwd"),
        "      31  passwd\r\n"
    );
}

#[test]
fn cat_reads_initramfs_files() {
    let mut shell = shell(true);
    assert_eq!(
        run_text(&mut shell, "cat /bin/hello"),
        "hello from initramfs\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "cat /etc/passwd"),
        "root:x:0:0:root:/root:/bin/sh\n"
    );
}

#[test]
fn cat_of_a_directory_is_an_error() {
    let mut shell = shell(true);
    let out = run_text(&mut shell, "cat /bin");
    assert!(out.starts_with("cat: /bin: "), "unexpected: {out:?}");
}

#[test]
fn cat_of_a_missing_path_still_reports_not_found() {
    let mut shell = shell(true);
    assert_eq!(
        run_text(&mut shell, "cat /bin/missing"),
        "cat: /bin/missing: nicht gefunden\r\n"
    );
}

// ---------------------------------------------------------------------------
// Writes are refused inside the initramfs tree
// ---------------------------------------------------------------------------

#[test]
fn write_commands_refuse_initramfs_paths() {
    let mut shell = shell(true);

    let out = run_text(&mut shell, "write /bin/x text");
    assert!(out.contains("read-only filesystem"), "{out:?}");
    assert!(out.starts_with("write: /bin/x: "), "{out:?}");

    let out = run_text(&mut shell, "touch /bin/new");
    assert!(out.contains("read-only filesystem"), "{out:?}");

    let out = run_text(&mut shell, "mkdir /bin/dir");
    assert!(out.contains("read-only filesystem"), "{out:?}");

    let out = run_text(&mut shell, "rm /bin/busybox");
    assert!(out.contains("read-only filesystem"), "{out:?}");

    let out = run_text(&mut shell, "rm -r /etc");
    assert!(out.contains("read-only filesystem"), "{out:?}");

    let out = run_text(&mut shell, "mv /bin/hello /home/hello");
    assert!(out.contains("read-only filesystem"), "{out:?}");

    // Nothing was created in the RAMFS either.
    let mut io = MockIo::default();
    shell.execute_line(&mut io, "ls /bin");
    assert_eq!(io.text(), "busybox\r\nhello\r\nsh\r\n");
}

#[test]
fn writes_inside_initramfs_directories_are_refused_relative_too() {
    let mut shell = shell(true);
    assert_eq!(run_text(&mut shell, "cd /bin"), "");
    let out = run_text(&mut shell, "write note.txt hallo");
    assert!(out.contains("read-only filesystem"), "{out:?}");
}

#[test]
fn ramfs_paths_stay_writable_while_initramfs_is_mounted() {
    let mut shell = shell(true);
    assert_eq!(run_text(&mut shell, "write /home/note.txt hallo welt"), "");
    assert_eq!(run_text(&mut shell, "cat /home/note.txt"), "hallo welt\r\n");
    assert_eq!(run_text(&mut shell, "touch /tmp/x"), "");
    assert_eq!(run_text(&mut shell, "ls /home"), "note.txt\r\n");
}

// ---------------------------------------------------------------------------
// Navigation and overlay rules
// ---------------------------------------------------------------------------

#[test]
fn cd_accepts_initramfs_directories() {
    let mut shell = shell(true);
    assert_eq!(run_text(&mut shell, "cd /bin"), "");
    assert_eq!(run_text(&mut shell, "pwd"), "/bin\r\n");
    assert_eq!(run_text(&mut shell, "ls"), "busybox\r\nhello\r\nsh\r\n");

    assert_eq!(run_text(&mut shell, "cd .."), "");
    assert_eq!(run_text(&mut shell, "pwd"), "/\r\n");

    assert_eq!(run_text(&mut shell, "cd /etc"), "");
    assert_eq!(run_text(&mut shell, "pwd"), "/etc\r\n");
}

#[test]
fn ls_of_the_shared_root_merges_both_filesystems() {
    let mut shell = shell(true);
    let out = run_text(&mut shell, "ls /");
    // Initramfs entries ...
    assert!(out.contains("bin/"), "{out:?}");
    assert!(out.contains("etc/"), "{out:?}");
    // ... plus the RAMFS directories.
    assert!(out.contains("home/"), "{out:?}");
    assert!(out.contains("tmp/"), "{out:?}");
    assert_eq!(out, "bin/\r\netc/\r\nhome/\r\ntmp/\r\n");
}

#[test]
fn initramfs_shadows_a_ramfs_file_of_the_same_name() {
    let mut shell = shell(true);
    // /bin is an initramfs directory, so the RAMFS entry must not win.
    assert_eq!(
        run_text(&mut shell, "ls /bin"),
        "busybox\r\nhello\r\nsh\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "cat /bin/hello"),
        "hello from initramfs\r\n"
    );
}

// ---------------------------------------------------------------------------
// No initramfs: everything behaves exactly like before
// ---------------------------------------------------------------------------

#[test]
fn without_initramfs_the_ramfs_is_used_alone() {
    let mut shell = shell(false);
    assert_eq!(run_text(&mut shell, "ls /bin"), "");
    assert_eq!(run_text(&mut shell, "write /bin/x text"), "");
    assert_eq!(run_text(&mut shell, "cat /bin/x"), "text\r\n");
    assert_eq!(run_text(&mut shell, "ls /bin"), "x\r\n");
    assert_eq!(
        run_text(&mut shell, "cat /bin/missing"),
        "cat: /bin/missing: nicht gefunden\r\n"
    );
}

#[test]
fn shell_context_is_clone_with_an_initramfs_reference() {
    let ctx = context(true);
    let copy = ctx.clone();
    assert!(copy.initramfs.is_some());
    assert_eq!(copy.cwd, "/");
}
