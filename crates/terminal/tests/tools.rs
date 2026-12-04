//! Integration tests for automatic tool discovery (`/apps` + `/disk/bin` PATH).
//!
//! Everything runs on the host with a RAMFS seed and a mock `Exec` hook, so the
//! tests exercise the same shell code the UEFI/kernel shell uses.

use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::Mutex;

use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::shell::{Exec, ExecError, Shell, ShellContext};

const ELF_HEAD: &[u8] = b"\x7fELF\x02\x01\x01\x00rkos-test-program";

#[derive(Default)]
struct MockExec {
    calls: AtomicUsize,
    code: AtomicI32,
    path: Mutex<String>,
    args: Mutex<Vec<String>>,
}

impl MockExec {
    fn leak() -> &'static MockExec {
        Box::leak(Box::new(MockExec::default()))
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn path(&self) -> String {
        self.path.lock().unwrap().clone()
    }

    fn args(&self) -> Vec<String> {
        self.args.lock().unwrap().clone()
    }
}

impl Exec for MockExec {
    fn run(&self, path: &str, args: &[&str]) -> Result<i32, ExecError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.path.lock().unwrap() = path.to_string();
        *self.args.lock().unwrap() = args.iter().map(|a| a.to_string()).collect();
        Ok(self.code.load(Ordering::SeqCst))
    }
}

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
        String::from_utf8_lossy(&self.out).into_owned()
    }
}

fn mkdir_p(ctx: &mut ShellContext, path: &str) {
    let mut current = String::new();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        current.push('/');
        current.push_str(part);
        let _ = ctx.fs.mkdir(&current);
    }
}

/// Build a shell whose RAMFS contains `files` (path, content).
fn shell_with(files: &[(&str, &[u8])], exec: Option<&'static MockExec>) -> Shell {
    let mut ctx = ShellContext::new(0, String::new());
    for (path, content) in files {
        let parent = match path.rfind('/') {
            Some(0) => "/",
            Some(index) => &path[..index],
            None => "/",
        };
        mkdir_p(&mut ctx, parent);
        ctx.fs.write(path, content).expect("seed ramfs file");
    }
    ctx.exec = exec.map(|exec| exec as &'static dyn Exec);
    let mut shell = Shell::new(ctx);
    shell.init();
    shell
}

fn run_line(shell: &mut Shell, line: &str) -> String {
    let mut io = MockIo::default();
    shell.execute_line(&mut io, line);
    io.text()
}

fn elf_files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("/apps/hello.elf", ELF_HEAD),
        ("/apps/plain", ELF_HEAD),
        ("/apps/notes.txt", b"just text"),
        ("/system/sys.elf", ELF_HEAD),
        ("/disk/apps/disk.elf", ELF_HEAD),
    ]
}

#[test]
fn elf_in_apps_is_an_automatic_command() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&elf_files(), Some(exec));

    assert_eq!(run_line(&mut shell, "hello welt"), "");
    assert_eq!(exec.calls(), 1);
    assert_eq!(exec.path(), "/apps/hello.elf");
    assert_eq!(exec.args(), vec!["welt"]);

    // File without the .elf suffix is found through its ELF magic.
    assert_eq!(run_line(&mut shell, "plain"), "");
    assert_eq!(exec.path(), "/apps/plain");

    assert_eq!(run_line(&mut shell, "which hello"), "/apps/hello.elf\r\n");
    assert_eq!(
        run_line(&mut shell, "type hello"),
        "hello ist /apps/hello.elf\r\n"
    );
    let tools = run_line(&mut shell, "tools");
    assert!(tools.contains("hello"), "tools output: {tools:?}");
    assert!(tools.contains("/apps/hello.elf"), "tools output: {tools:?}");
    assert!(tools.contains("plain"), "tools output: {tools:?}");
    assert!(!tools.contains("notes.txt"), "non-ELF must be filtered");
}

#[test]
fn system_and_disk_apps_are_not_on_the_path() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&elf_files(), Some(exec));

    assert_eq!(
        run_line(&mut shell, "sys"),
        "sys: command not found (help)\r\n"
    );
    assert_eq!(
        run_line(&mut shell, "disk"),
        "disk: command not found (help)\r\n"
    );
    assert_eq!(exec.calls(), 0);

    // `run` starts them explicitly.
    assert_eq!(run_line(&mut shell, "run /system/sys.elf a b"), "");
    assert_eq!(exec.path(), "/system/sys.elf");
    assert_eq!(exec.args(), vec!["a", "b"]);
    assert_eq!(run_line(&mut shell, "run /disk/apps/disk.elf"), "");
    assert_eq!(exec.path(), "/disk/apps/disk.elf");
    assert_eq!(exec.calls(), 2);
}

#[test]
fn builtin_commands_win_over_same_named_tools() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&[("/apps/ls", ELF_HEAD)], Some(exec));

    let out = run_line(&mut shell, "ls /");
    assert!(out.contains("apps/"), "builtin ls did not run: {out:?}");
    assert_eq!(exec.calls(), 0, "tool must not shadow the builtin");

    let typed = run_line(&mut shell, "type ls");
    assert!(typed.contains("Shell-Builtin"), "{typed:?}");
    assert!(typed.contains("/apps/ls"), "conflict not shown: {typed:?}");
    assert_eq!(run_line(&mut shell, "which ls"), "ls: shell builtin\r\n");

    // Explicit run bypasses the builtin.
    assert_eq!(run_line(&mut shell, "run /apps/ls"), "");
    assert_eq!(exec.calls(), 1);
}

#[test]
fn empty_search_path_disables_discovery() {
    let exec = MockExec::leak();
    let mut ctx = ShellContext::new(0, String::new());
    mkdir_p(&mut ctx, "/apps");
    ctx.fs.write("/apps/hello.elf", ELF_HEAD).unwrap();
    ctx.search_paths = &[];
    ctx.exec = Some(exec as &'static dyn Exec);
    let mut shell = Shell::new(ctx);
    shell.init();

    assert_eq!(
        run_line(&mut shell, "hello"),
        "hello: command not found (help)\r\n"
    );
    assert!(run_line(&mut shell, "tools").contains("keine ELF-Programme"));
    assert_eq!(run_line(&mut shell, "run /apps/hello.elf"), "");
}

#[test]
fn run_reports_missing_non_elf_and_directory() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&elf_files(), Some(exec));
    assert_eq!(
        run_line(&mut shell, "run /apps/missing.elf"),
        "run: /apps/missing.elf: ENOENT (nicht gefunden)\r\n"
    );
    assert_eq!(
        run_line(&mut shell, "run /apps"),
        "run: /apps: EISDIR (ist ein Verzeichnis)\r\n"
    );
    assert_eq!(
        run_line(&mut shell, "run /apps/notes.txt"),
        "run: /apps/notes.txt: ENOEXEC (kein ELF-Programm)\r\n"
    );
    assert_eq!(
        run_line(&mut shell, "run"),
        "run: PFAD oder NAME fehlt\r\nusage: run NAME|PFAD [ARGS...]\r\n"
    );

    let mut shell = shell_with(&elf_files(), None);
    assert_eq!(
        run_line(&mut shell, "run /apps/hello.elf"),
        "exec: Prozess-API nicht verfuegbar\r\n"
    );
}

#[test]
fn nonzero_exit_code_is_reported() {
    let exec = MockExec::leak();
    exec.code.store(7, Ordering::SeqCst);
    let mut shell = shell_with(&elf_files(), Some(exec));
    assert_eq!(run_line(&mut shell, "hello"), "hello: exit code 7\r\n");
}

#[test]
fn completion_offers_tools_paths_and_directories() {
    let exec = MockExec::leak();
    let shell = shell_with(&elf_files(), Some(exec));

    let commands = shell.complete_at("", "", true);
    assert!(commands.contains(&String::from("hello")), "{commands:?}");
    assert!(commands.contains(&String::from("plain")));
    assert!(commands.contains(&String::from("ls"))); // builtin
    assert!(!commands.contains(&String::from("sys")));

    // First-word prefix: the tool and the built-in `help` both match.
    let he = shell.complete_at("he", "he", true);
    assert!(he.contains(&String::from("hello")), "{he:?}");
    assert!(he.contains(&String::from("help")), "{he:?}");

    // Argument completion resolves directories.
    assert_eq!(
        shell.complete_at("cat /a", "/a", false),
        vec![String::from("/apps/")]
    );
    assert_eq!(
        shell.complete_at("run /apps/he", "/apps/he", false),
        vec![String::from("/apps/hello.elf")]
    );
    assert_eq!(
        shell.complete_at("cat /apps/no", "/apps/no", false),
        vec![String::from("/apps/notes.txt")]
    );
    // `cd` only completes directories.
    assert!(shell.complete_at("cd /apps/h", "/apps/h", false).is_empty());
    // Relative completion from "/".
    assert!(shell
        .complete_at("cat ap", "ap", false)
        .contains(&String::from("apps/")));
}

#[test]
fn run_resolves_bare_names_from_apps() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&elf_files(), Some(exec));

    assert_eq!(run_line(&mut shell, "run hello arg1 arg2"), "");
    assert_eq!(exec.path(), "/apps/hello.elf");
    assert_eq!(exec.args(), vec!["arg1", "arg2"]);

    // An explicit ".elf" name also resolves through the PATH.
    assert_eq!(run_line(&mut shell, "run hello.elf"), "");
    assert_eq!(exec.path(), "/apps/hello.elf");

    // A name that only exists under /system is not on the PATH; the error
    // names the searched directories so a missing /disk is obvious.
    let out = run_line(&mut shell, "run sys");
    assert!(out.contains("/apps/sys.elf"), "message: {out:?}");
    assert!(out.contains("/disk/bin/sys.elf"), "message: {out:?}");
}

#[test]
fn apps_alias_lists_the_same_programs_as_tools() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&elf_files(), Some(exec));
    let apps = run_line(&mut shell, "apps");
    let tools = run_line(&mut shell, "tools");
    assert_eq!(apps, tools);
    assert!(apps.contains("/apps/hello.elf"), "{apps:?}");
}

#[test]
fn run_completion_offers_program_names_and_paths() {
    let exec = MockExec::leak();
    let shell = shell_with(&elf_files(), Some(exec));

    let names = shell.complete_at("run ", "", false);
    assert!(names.contains(&String::from("hello")), "{names:?}");
    assert!(names.contains(&String::from("plain")), "{names:?}");
    assert!(
        !names.contains(&String::from("ls")),
        "builtins are not programs"
    );

    let paths = shell.complete_at("run /apps/he", "/apps/he", false);
    assert_eq!(paths, vec![String::from("/apps/hello.elf")]);

    let prefix = shell.complete_at("run pl", "pl", false);
    assert_eq!(prefix, vec![String::from("plain")]);
}

#[test]
fn cli_and_context_completion_reflect_new_files() {
    // A tool added after the shell was created is still found (discovery is
    // live, not a cached list).
    let exec = MockExec::leak();
    let mut shell = shell_with(&[], Some(exec));
    assert!(run_line(&mut shell, "tools").contains("keine ELF-Programme"));
    mkdir_p(&mut shell.ctx, "/apps");
    shell.ctx.fs.write("/apps/new.elf", ELF_HEAD).unwrap();
    assert!(shell
        .complete_at("new", "new", true)
        .contains(&String::from("new")));
    assert_eq!(run_line(&mut shell, "new"), "");
    assert_eq!(exec.path(), "/apps/new.elf");
}

#[test]
fn busybox_on_the_data_disk_is_on_the_path() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&[("/disk/bin/busybox", ELF_HEAD)], Some(exec));

    // Bare name: /apps first, then /disk/bin.
    assert_eq!(run_line(&mut shell, "run busybox ls"), "");
    assert_eq!(exec.path(), "/disk/bin/busybox");
    assert_eq!(exec.args(), vec!["ls"]);

    // The explicit data-disk path works as well.
    assert_eq!(
        run_line(&mut shell, "run /disk/bin/busybox cat /etc/motd"),
        ""
    );
    assert_eq!(exec.path(), "/disk/bin/busybox");
    assert_eq!(exec.args(), vec!["cat", "/etc/motd"]);
}

#[test]
fn apps_wins_over_the_data_disk_for_the_same_name() {
    let exec = MockExec::leak();
    let mut shell = shell_with(
        &[("/apps/busybox", ELF_HEAD), ("/disk/bin/busybox", ELF_HEAD)],
        Some(exec),
    );
    assert_eq!(run_line(&mut shell, "run busybox ls"), "");
    assert_eq!(exec.path(), "/apps/busybox");
}

#[test]
fn missing_busybox_names_the_data_disk_path() {
    let exec = MockExec::leak();
    let mut shell = shell_with(&[], Some(exec));
    let out = run_line(&mut shell, "run busybox ls");
    assert!(
        out.contains("busybox: nicht gefunden (/disk/bin/busybox)"),
        "message: {out:?}"
    );
    assert_eq!(exec.calls(), 0);
}

#[test]
fn shellfs_read_prefix_returns_only_the_elf_magic() {
    let mut ctx = ShellContext::new(0, String::new());
    mkdir_p(&mut ctx, "/apps");
    ctx.fs
        .write("/apps/big.elf", b"\x7fELF\x02\x01\x01\x00rest")
        .unwrap();
    assert_eq!(
        ctx.fs.read_prefix("/apps/big.elf", 4).expect("prefix"),
        b"\x7fELF"
    );
    // A full read still returns the whole file.
    assert_eq!(
        ctx.fs.read("/apps/big.elf").map(|data| data.len()),
        Some(12)
    );
}
