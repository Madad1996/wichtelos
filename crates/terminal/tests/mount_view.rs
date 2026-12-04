//! Integration tests for writable mounts in the shell.
//!
//! `MockFat` is an in-memory stand-in for the kernel's FAT32 `/disk` mount. The
//! tests cover the shell-level contract: `write`/`touch`/`mkdir`/`rm` reach the
//! mounted filesystem, `ls`/`cat`/`cd` read from it, mount prefixes are resolved
//! longest-first, a mount shadows the RAMFS below its prefix, and the read-only
//! initramfs is still refused when mounts are present.

use std::collections::BTreeMap;
use std::sync::Mutex;

use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::mount::{Mount, MountError, MountFs};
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
// Mock FAT filesystem
// ---------------------------------------------------------------------------

enum Node {
    File(Vec<u8>),
    Dir,
}

struct MockFat {
    prefix: &'static str,
    nodes: Mutex<BTreeMap<String, Node>>,
}

fn parent_of(path: &str) -> Option<&str> {
    if path == "/" || path.is_empty() {
        return None;
    }
    match path.rfind('/') {
        Some(0) => Some("/"),
        Some(index) => Some(&path[..index]),
        None => None,
    }
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_under(prefix: &str, path: &str) -> bool {
    path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

impl MockFat {
    fn leak(prefix: &'static str) -> &'static MockFat {
        let mut nodes = BTreeMap::new();
        nodes.insert(String::from(prefix), Node::Dir);
        std::boxed::Box::leak(std::boxed::Box::new(MockFat {
            prefix,
            nodes: Mutex::new(nodes),
        }))
    }

    fn nodes(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Node>> {
        self.nodes.lock().expect("mock fat lock")
    }
}

impl MountFs for MockFat {
    fn is_dir(&self, path: &str) -> bool {
        if !is_under(self.prefix, path) {
            return false;
        }
        matches!(self.nodes().get(path), Some(Node::Dir))
    }

    fn list(&self, dir: &str) -> Vec<String> {
        if !is_under(self.prefix, dir) {
            return Vec::new();
        }
        let nodes = self.nodes();
        let mut names = Vec::new();
        for path in nodes.keys() {
            if path != dir && parent_of(path) == Some(dir) {
                names.push(String::from(name_of(path)));
            }
        }
        names
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        if !is_under(self.prefix, path) {
            return None;
        }
        match self.nodes().get(path) {
            Some(Node::File(content)) => Some(content.clone()),
            _ => None,
        }
    }

    fn size(&self, path: &str) -> Option<u64> {
        if !is_under(self.prefix, path) {
            return None;
        }
        match self.nodes().get(path) {
            Some(Node::File(content)) => Some(content.len() as u64),
            _ => None,
        }
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), MountError> {
        if !is_under(self.prefix, path) {
            return Err(MountError::NotFound);
        }
        let parent = parent_of(path).ok_or(MountError::IsADirectory)?;
        let mut nodes = self.nodes();
        if !matches!(nodes.get(parent), Some(Node::Dir)) {
            return Err(MountError::NotADirectory);
        }
        if matches!(nodes.get(path), Some(Node::Dir)) {
            return Err(MountError::IsADirectory);
        }
        nodes.insert(String::from(path), Node::File(data.to_vec()));
        Ok(())
    }

    fn mkdir(&self, path: &str) -> Result<(), MountError> {
        if !is_under(self.prefix, path) {
            return Err(MountError::NotFound);
        }
        let parent = parent_of(path).ok_or(MountError::IsADirectory)?;
        let mut nodes = self.nodes();
        if nodes.contains_key(path) {
            return Err(MountError::Exists);
        }
        if !matches!(nodes.get(parent), Some(Node::Dir)) {
            return Err(MountError::NotADirectory);
        }
        nodes.insert(String::from(path), Node::Dir);
        Ok(())
    }

    fn remove(&self, path: &str) -> Result<(), MountError> {
        if path == self.prefix || !is_under(self.prefix, path) {
            return Err(MountError::Unsupported);
        }
        let mut nodes = self.nodes();
        if !nodes.contains_key(path) {
            return Err(MountError::NotFound);
        }
        let prefix = format!("{path}/");
        let doomed: Vec<String> = nodes
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .cloned()
            .collect();
        for key in doomed {
            nodes.remove(&key);
        }
        nodes.remove(path);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Mock initramfs (one directory, no files)
// ---------------------------------------------------------------------------

struct MockRo;

impl ReadOnlyFs for MockRo {
    fn is_dir(&self, path: &str) -> bool {
        path == "/" || path == "/bin"
    }

    fn list(&self, dir: &str) -> Vec<String> {
        if dir == "/" {
            vec![String::from("bin")]
        } else {
            Vec::new()
        }
    }

    fn read(&self, _path: &str) -> Option<&[u8]> {
        None
    }

    fn size(&self, _path: &str) -> Option<u64> {
        None
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mount(prefix: &'static str) -> Mount {
    let fs: &'static MockFat = MockFat::leak(prefix);
    Mount {
        prefix: fs.prefix,
        fs,
    }
}

fn mounts(entries: Vec<Mount>) -> &'static [Mount] {
    std::boxed::Box::leak(entries.into_boxed_slice())
}

fn disk() -> &'static [Mount] {
    mounts(vec![mount("/disk")])
}

fn shell_with(mounts: &'static [Mount]) -> Shell {
    let mut ctx = ShellContext::new(0, String::new());
    ctx.mounts = mounts;
    let mut shell = Shell::new(ctx);
    shell.init();
    shell
}

fn run_text(shell: &mut Shell, line: &str) -> String {
    let mut io = MockIo::default();
    shell.execute_line(&mut io, line);
    io.text()
}

// ---------------------------------------------------------------------------
// write / ls / cat roundtrip
// ---------------------------------------------------------------------------

#[test]
fn write_ls_cat_roundtrip_on_disk() {
    let mut shell = shell_with(disk());
    assert_eq!(run_text(&mut shell, "write /disk/hello.txt hallo welt"), "");
    assert_eq!(run_text(&mut shell, "ls /disk"), "hello.txt\r\n");
    assert_eq!(
        run_text(&mut shell, "ls -l /disk"),
        "      10  hello.txt\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "cat /disk/hello.txt"),
        "hallo welt\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "ls -l /disk/hello.txt"),
        "      10  hello.txt\r\n"
    );
}

#[test]
fn touch_creates_an_empty_file_on_disk() {
    let mut shell = shell_with(disk());
    assert_eq!(run_text(&mut shell, "touch /disk/empty.txt"), "");
    assert_eq!(
        run_text(&mut shell, "ls -l /disk"),
        "       0  empty.txt\r\n"
    );
    // Touching an existing file must not truncate it.
    run_text(&mut shell, "write /disk/empty.txt text");
    assert_eq!(run_text(&mut shell, "touch /disk/empty.txt"), "");
    assert_eq!(run_text(&mut shell, "cat /disk/empty.txt"), "text\r\n");
}

#[test]
fn mkdir_rm_and_errors_on_disk() {
    let mut shell = shell_with(disk());
    assert_eq!(run_text(&mut shell, "mkdir /disk/dir"), "");
    assert_eq!(run_text(&mut shell, "ls /disk"), "dir/\r\n");
    assert_eq!(
        run_text(&mut shell, "mkdir /disk/dir"),
        "mkdir: /disk/dir: existiert bereits\r\n"
    );
    assert_eq!(run_text(&mut shell, "write /disk/dir/a.txt inhalt"), "");
    assert_eq!(run_text(&mut shell, "cat /disk/dir/a.txt"), "inhalt\r\n");

    let out = run_text(&mut shell, "rm /disk/dir");
    assert!(out.starts_with("rm: /disk/dir: "), "{out:?}");
    assert!(out.contains("rm -r"), "{out:?}");

    assert_eq!(run_text(&mut shell, "rm -r /disk/dir"), "");
    assert_eq!(run_text(&mut shell, "ls /disk"), "");
    assert_eq!(
        run_text(&mut shell, "cat /disk/dir/a.txt"),
        "cat: /disk/dir/a.txt: nicht gefunden\r\n"
    );
}

#[test]
fn mount_errors_are_reported_in_german() {
    let mut shell = shell_with(disk());
    assert_eq!(
        run_text(&mut shell, "write /disk/missing/x.txt text"),
        "write: /disk/missing/x.txt: kein Verzeichnis\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "mkdir /disk/missing/sub"),
        "mkdir: /disk/missing/sub: kein Verzeichnis\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "rm /disk/missing.txt"),
        "rm: /disk/missing.txt: nicht gefunden\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "cat /disk"),
        "cat: /disk: ist ein Verzeichnis\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "ls /disk/missing"),
        "ls: /disk/missing: nicht gefunden\r\n"
    );
}

// ---------------------------------------------------------------------------
// Prefix resolution and shadowing
// ---------------------------------------------------------------------------

#[test]
fn longest_mount_prefix_wins() {
    let mounts = mounts(vec![mount("/disk"), mount("/disk2")]);
    let mut shell = shell_with(mounts);

    assert_eq!(run_text(&mut shell, "write /disk/a.txt eins"), "");
    assert_eq!(run_text(&mut shell, "write /disk2/b.txt zwei"), "");
    assert_eq!(run_text(&mut shell, "ls /disk"), "a.txt\r\n");
    assert_eq!(run_text(&mut shell, "ls /disk2"), "b.txt\r\n");
    assert_eq!(
        run_text(&mut shell, "cat /disk/b.txt"),
        "cat: /disk/b.txt: nicht gefunden\r\n"
    );

    // Both mount points appear in the (sorted) root listing.
    assert_eq!(
        run_text(&mut shell, "ls /"),
        "bin/\r\ndisk/\r\ndisk2/\r\nhome/\r\ntmp/\r\n"
    );
}

#[test]
fn mount_shadows_the_ramfs_below_its_prefix() {
    let mounts = disk();
    let mut ctx = ShellContext::new(0, String::new());
    ctx.mounts = mounts;
    // A RAMFS file with the same name must lose against the mount.
    ctx.fs.mkdir("/disk").expect("ramfs mkdir");
    ctx.fs
        .write("/disk/shadow.txt", b"from ramfs")
        .expect("ramfs write");
    let mut shell = Shell::new(ctx);
    shell.init();

    assert_eq!(
        run_text(&mut shell, "write /disk/shadow.txt from mount"),
        ""
    );
    assert_eq!(
        run_text(&mut shell, "cat /disk/shadow.txt"),
        "from mount\r\n"
    );
    // `/` shows the mount point once, not the RAMFS /disk directory.
    assert_eq!(
        run_text(&mut shell, "ls /"),
        "bin/\r\ndisk/\r\nhome/\r\ntmp/\r\n"
    );
}

#[test]
fn cd_into_a_mount_and_use_relative_paths() {
    let mut shell = shell_with(disk());
    assert_eq!(run_text(&mut shell, "cd /disk"), "");
    assert_eq!(run_text(&mut shell, "pwd"), "/disk\r\n");
    assert_eq!(run_text(&mut shell, "write note.txt hallo"), "");
    assert_eq!(run_text(&mut shell, "ls"), "note.txt\r\n");
    assert_eq!(run_text(&mut shell, "cat note.txt"), "hallo\r\n");
    assert_eq!(run_text(&mut shell, "cd .."), "");
    assert_eq!(run_text(&mut shell, "pwd"), "/\r\n");
    assert_eq!(run_text(&mut shell, "cat /disk/note.txt"), "hallo\r\n");
}

#[test]
fn cd_to_a_mount_point_works_without_an_entry_in_other_filesystems() {
    let mounts = mounts(vec![mount("/disk2")]);
    let mut shell = shell_with(mounts);
    assert_eq!(run_text(&mut shell, "cd /disk2"), "");
    assert_eq!(run_text(&mut shell, "pwd"), "/disk2\r\n");
}

#[test]
fn mv_across_mounts_is_rejected_cleanly() {
    let mut shell = shell_with(disk());
    run_text(&mut shell, "write /disk/a.txt a");
    let out = run_text(&mut shell, "mv /disk/a.txt /home/a.txt");
    assert_eq!(out, "mv: /disk/a.txt: auf Mounts nicht unterstuetzt\r\n");
}

// ---------------------------------------------------------------------------
// Interaction with the read-only initramfs
// ---------------------------------------------------------------------------

#[test]
fn initramfs_paths_stay_read_only_while_a_mount_is_present() {
    let mut ctx = ShellContext::new(0, String::new());
    ctx.initramfs = Some(&MockRo);
    ctx.mounts = disk();
    let mut shell = Shell::new(ctx);
    shell.init();

    assert_eq!(
        run_text(&mut shell, "write /bin/x text"),
        "write: /bin/x: read-only filesystem\r\n"
    );
    // Mounts are unaffected by the read-only overlay.
    assert_eq!(run_text(&mut shell, "write /disk/x.txt text"), "");
    assert_eq!(run_text(&mut shell, "cat /disk/x.txt"), "text\r\n");
    // And `/` lists both the initramfs entry and the mount point.
    assert_eq!(
        run_text(&mut shell, "ls /"),
        "bin/\r\ndisk/\r\nhome/\r\ntmp/\r\n"
    );
}

// ---------------------------------------------------------------------------
// No mounts: unchanged behaviour
// ---------------------------------------------------------------------------

#[test]
fn without_mounts_only_ramfs_and_initramfs_are_used() {
    let mut shell = shell_with(&[]);
    assert_eq!(run_text(&mut shell, "ls /"), "bin/\r\nhome/\r\ntmp/\r\n");
    assert_eq!(run_text(&mut shell, "write /tmp/a.txt ok"), "");
    assert_eq!(run_text(&mut shell, "cat /tmp/a.txt"), "ok\r\n");
    assert_eq!(
        run_text(&mut shell, "ls /disk"),
        "ls: /disk: nicht gefunden\r\n"
    );
}

#[test]
fn shell_context_is_clone_with_mounts() {
    let mounts = disk();
    let mut ctx = ShellContext::new(0, String::new());
    ctx.mounts = mounts;
    let copy = ctx.clone();
    assert_eq!(copy.mounts.len(), 1);
    assert_eq!(copy.mounts[0].prefix, "/disk");
}
