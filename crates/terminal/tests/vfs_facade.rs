//! Host tests for the VFS syscall facade (`ShellContext::new_process`).
//!
//! A mock `Vfs` stands in for the userland syscall layer (`openat`/`read`/
//! `getdents64`/...), so the ordinary shell commands are exercised without any
//! kernel type.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::ramfs::{DirEntry, FsError};
use rkos_terminal::shell::{Exec, ExecError, Shell, ShellContext};
use rkos_terminal::Vfs;

const ELF: &[u8] = b"\x7fELF\x02\x01\x01\x00rkos";

enum Node {
    Dir,
    File(Vec<u8>),
}

struct MockVfs {
    nodes: Mutex<BTreeMap<String, Node>>,
}

impl MockVfs {
    fn leak() -> &'static MockVfs {
        let mut nodes = BTreeMap::new();
        nodes.insert(String::from("/"), Node::Dir);
        for dir in ["/apps", "/etc", "/home", "/tmp", "/disk"] {
            nodes.insert(String::from(dir), Node::Dir);
        }
        nodes.insert(
            String::from("/etc/motd"),
            Node::File(b"hallo vfs\n".to_vec()),
        );
        nodes.insert(String::from("/apps/hello.elf"), Node::File(ELF.to_vec()));
        Box::leak(Box::new(MockVfs {
            nodes: Mutex::new(nodes),
        }))
    }

    fn nodes(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Node>> {
        self.nodes.lock().unwrap()
    }

    fn parent(path: &str) -> &str {
        match path.rfind('/') {
            Some(0) => "/",
            Some(index) => &path[..index],
            None => "/",
        }
    }

    fn name(path: &str) -> &str {
        path.rsplit('/').next().unwrap_or(path)
    }
}

impl Vfs for MockVfs {
    fn exists(&self, path: &str) -> bool {
        self.nodes().contains_key(path)
    }

    fn is_dir(&self, path: &str) -> bool {
        matches!(self.nodes().get(path), Some(Node::Dir))
    }

    fn is_file(&self, path: &str) -> bool {
        matches!(self.nodes().get(path), Some(Node::File(_)))
    }

    fn list(&self, dir: &str) -> Vec<DirEntry> {
        let nodes = self.nodes();
        let mut out = Vec::new();
        for (path, node) in nodes.iter() {
            if path != dir && Self::parent(path) == dir {
                let size = match node {
                    Node::File(data) => data.len() as u64,
                    Node::Dir => 0,
                };
                out.push(DirEntry {
                    name: String::from(Self::name(path)),
                    is_dir: matches!(node, Node::Dir),
                    size,
                    inode: 0,
                });
            }
        }
        out
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        match self.nodes().get(path) {
            Some(Node::File(data)) => Some(data.clone()),
            _ => None,
        }
    }

    fn size(&self, path: &str) -> Option<u64> {
        match self.nodes().get(path) {
            Some(Node::File(data)) => Some(data.len() as u64),
            _ => None,
        }
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), FsError> {
        let mut nodes = self.nodes();
        if !matches!(nodes.get(Self::parent(path)), Some(Node::Dir)) {
            return Err(FsError::NotADirectory);
        }
        if matches!(nodes.get(path), Some(Node::Dir)) {
            return Err(FsError::IsADirectory);
        }
        nodes.insert(String::from(path), Node::File(data.to_vec()));
        Ok(())
    }

    fn touch(&self, path: &str) -> Result<(), FsError> {
        if self.exists(path) {
            return Ok(());
        }
        self.write(path, b"")
    }

    fn mkdir(&self, path: &str) -> Result<(), FsError> {
        let mut nodes = self.nodes();
        if nodes.contains_key(path) {
            return Err(FsError::Exists);
        }
        if !matches!(nodes.get(Self::parent(path)), Some(Node::Dir)) {
            return Err(FsError::NotADirectory);
        }
        nodes.insert(String::from(path), Node::Dir);
        Ok(())
    }

    fn remove(&self, path: &str) -> Result<(), FsError> {
        let mut nodes = self.nodes();
        if !nodes.contains_key(path) {
            return Err(FsError::NotFound);
        }
        nodes.remove(path);
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), FsError> {
        let mut nodes = self.nodes();
        let node = nodes.remove(from).ok_or(FsError::NotFound)?;
        nodes.insert(String::from(to), node);
        Ok(())
    }

    fn entries(&self) -> usize {
        self.nodes().len()
    }

    fn files(&self) -> usize {
        self.nodes()
            .values()
            .filter(|node| matches!(node, Node::File(_)))
            .count()
    }

    fn dirs(&self) -> usize {
        self.nodes()
            .values()
            .filter(|node| matches!(node, Node::Dir))
            .count()
    }

    fn used_bytes(&self) -> u64 {
        self.nodes()
            .values()
            .map(|node| match node {
                Node::File(data) => data.len() as u64,
                Node::Dir => 0,
            })
            .sum()
    }
}

struct MockExec {
    calls: AtomicUsize,
    path: Mutex<String>,
}

impl MockExec {
    fn leak() -> &'static MockExec {
        Box::leak(Box::new(MockExec {
            calls: AtomicUsize::new(0),
            path: Mutex::new(String::new()),
        }))
    }
}

impl Exec for MockExec {
    fn run(&self, path: &str, _args: &[&str]) -> Result<i32, ExecError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.path.lock().unwrap() = path.to_string();
        Ok(0)
    }
}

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

fn shell(vfs: &'static MockVfs, exec: Option<&'static MockExec>) -> Shell {
    let mut ctx = ShellContext::new_process(vfs);
    ctx.exec = exec.map(|exec| exec as &'static dyn Exec);
    let mut shell = Shell::new(ctx);
    shell.init();
    shell
}

fn run(shell: &mut Shell, line: &str) -> String {
    let mut io = MockIo { out: Vec::new() };
    shell.execute_line(&mut io, line);
    String::from_utf8_lossy(&io.out).into_owned()
}

#[test]
fn process_context_uses_the_vfs_and_disables_the_overlay() {
    let vfs = MockVfs::leak();
    let ctx = ShellContext::new_process(vfs);
    assert!(ctx.fs.is_vfs());
    assert!(ctx.initramfs.is_none());
    assert!(ctx.mounts.is_empty());
}

#[test]
fn ls_cat_write_mkdir_rm_run_over_the_vfs() {
    let vfs = MockVfs::leak();
    let exec = MockExec::leak();
    let mut shell = shell(vfs, Some(exec));

    let root = run(&mut shell, "ls /");
    assert!(root.contains("apps/"), "{root:?}");
    assert!(root.contains("etc/"), "{root:?}");
    assert!(root.contains("disk/"), "{root:?}");

    assert_eq!(run(&mut shell, "cat /etc/motd"), "hallo vfs\n");
    assert_eq!(run(&mut shell, "write /home/note.txt hallo vfs"), "");
    assert_eq!(run(&mut shell, "cat /home/note.txt"), "hallo vfs\r\n");
    assert!(run(&mut shell, "ls -l /home").contains("9  note.txt"));

    assert_eq!(run(&mut shell, "mkdir /tmp/dir"), "");
    assert_eq!(run(&mut shell, "write /tmp/dir/x data"), "");
    assert_eq!(run(&mut shell, "rm /tmp/dir/x"), "");
    assert_eq!(
        run(&mut shell, "cat /tmp/dir/x"),
        "cat: /tmp/dir/x: nicht gefunden\r\n"
    );

    assert_eq!(run(&mut shell, "which hello"), "/apps/hello.elf\r\n");
    assert_eq!(run(&mut shell, "hello arg"), "");
    assert_eq!(exec.calls.load(Ordering::SeqCst), 1);
    assert_eq!(exec.path.lock().unwrap().as_str(), "/apps/hello.elf");
}

#[test]
fn cd_and_pwd_work_on_the_vfs() {
    let vfs = MockVfs::leak();
    let mut shell = shell(vfs, None);
    assert_eq!(run(&mut shell, "cd /etc"), "");
    assert_eq!(run(&mut shell, "pwd"), "/etc\r\n");
    assert_eq!(run(&mut shell, "ls"), "motd\r\n");
    assert_eq!(
        run(&mut shell, "cd /missing"),
        "cd: /missing: nicht gefunden\r\n"
    );
    assert_eq!(run(&mut shell, "pwd"), "/etc\r\n");
}

#[test]
fn vfs_errors_are_reported_like_ramfs_errors() {
    let vfs = MockVfs::leak();
    let mut shell = shell(vfs, None);
    assert_eq!(
        run(&mut shell, "cat /nope"),
        "cat: /nope: nicht gefunden\r\n"
    );
    assert_eq!(
        run(&mut shell, "mkdir /apps"),
        "mkdir: /apps: existiert bereits\r\n"
    );
    assert_eq!(run(&mut shell, "rm /nope"), "rm: /nope: nicht gefunden\r\n");
}

#[test]
fn mem_reports_vfs_statistics() {
    let vfs = MockVfs::leak();
    let mut shell = shell(vfs, None);
    let mem = run(&mut shell, "mem");
    assert!(mem.contains("Eintraege"), "{mem:?}");
    assert!(mem.contains(&format!("{}", vfs.entries())));
    assert!(mem.contains(&format!("{} Bytes", vfs.used_bytes())));
}

#[cfg(feature = "surface")]
#[test]
fn surface_io_renders_shell_output_and_queues_keys() {
    use rkos_surface_client::Event;
    use rkos_terminal::surface::{SurfaceIo, SurfaceStyle};

    let vfs = MockVfs::leak();
    let mut shell = shell(vfs, None);
    let mut io = SurfaceIo::new(40, 8);
    shell.execute_line(&mut io, "ls /etc");
    assert!(
        io.visible_text().contains("motd"),
        "{:?}",
        io.visible_text()
    );

    io.push_event(&Event::Key {
        id: 1,
        code: 30, // a
        pressed: true,
        mods: 0,
    });
    assert_eq!(io.poll_key(), Some(Key::Char('a')));

    let mut pixels = vec![0u8; 40 * 8 * 8 * 16 * 4];
    let mut surface =
        rkos_surface_client::SurfaceBuffer::new(&mut pixels, 320, 128, 320 * 4).unwrap();
    io.render(&mut surface, &SurfaceStyle::default());
}
