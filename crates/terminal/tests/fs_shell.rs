//! Integration tests for the RAMFS and the shell command table.
//!
//! Everything runs on the host against a `Vec<u8>` text sink, so the tests
//! exercise the same code the UEFI bootloader uses.

use rkos_terminal::commands::{self, DateInfo, COMMANDS};
use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::ramfs::{FsError, RamFs, MAX_ENTRIES, MAX_FILE_SIZE};
use rkos_terminal::shell::{Shell, ShellContext};

// ---------------------------------------------------------------------------
// Mock terminal
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockIo {
    out: Vec<u8>,
    uptime: u64,
}

impl TextIo for MockIo {
    fn write(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn poll_key(&mut self) -> Option<Key> {
        None
    }

    fn uptime_ms(&self) -> u64 {
        self.uptime
    }
}

impl MockIo {
    fn text(&self) -> String {
        assert!(self.out.is_ascii(), "output must be ASCII: {:?}", self.out);
        String::from_utf8(self.out.clone()).expect("ASCII is valid UTF-8")
    }
}

fn new_context() -> ShellContext {
    ShellContext::new(0, String::new())
}

fn new_shell() -> Shell {
    Shell::new(new_context())
}

fn run(shell: &mut Shell, line: &str) -> MockIo {
    let mut io = MockIo::default();
    shell.execute_line(&mut io, line);
    io
}

fn run_text(shell: &mut Shell, line: &str) -> String {
    run(shell, line).text()
}

// ---------------------------------------------------------------------------
// Path normalisation
// ---------------------------------------------------------------------------

#[test]
fn resolve_collapses_slashes_dots_and_parents() {
    let fs = RamFs::new();

    assert_eq!(fs.resolve("//", "/"), "/");
    assert_eq!(fs.resolve("/", "/home"), "/");
    assert_eq!(fs.resolve("", "/home"), "/home");
    assert_eq!(fs.resolve(".", "/home"), "/home");
    assert_eq!(fs.resolve("./x", "/home"), "/home/x");
    assert_eq!(fs.resolve("x/.", "/home"), "/home/x");
    assert_eq!(fs.resolve("a/b/", "/tmp"), "/tmp/a/b");
    assert_eq!(fs.resolve("/home//./note.txt/", "/"), "/home/note.txt");
    assert_eq!(fs.resolve("..", "/"), "/");
    assert_eq!(fs.resolve("../..", "/home"), "/");
    assert_eq!(fs.resolve("../../x", "/tmp"), "/x");
    assert_eq!(fs.resolve("/home/../..", "/"), "/");
    assert_eq!(fs.resolve("/home/./adrian/../x", "/tmp"), "/home/x");
}

#[test]
fn relative_paths_resolve_against_cwd() {
    let fs = RamFs::new();
    assert_eq!(fs.resolve("a", "/tmp"), "/tmp/a");
    assert_eq!(fs.resolve("a", "/tmp/"), "/tmp/a");
    assert_eq!(fs.resolve("/a", "/tmp"), "/a");
    assert_eq!(fs.resolve("a/../b", "/tmp/"), "/tmp/b");
}

// ---------------------------------------------------------------------------
// Initial tree and metadata
// ---------------------------------------------------------------------------

#[test]
fn initial_tree_contains_standard_directories() {
    let fs = RamFs::new();
    for dir in ["/", "/home", "/tmp", "/bin"] {
        assert!(fs.exists(dir), "{dir} should exist");
        assert!(fs.is_dir(dir), "{dir} should be a directory");
        assert!(!fs.is_file(dir), "{dir} should not be a file");
    }
    let names: Vec<String> = fs.list("/").into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["bin", "home", "tmp"]);

    let home = fs.metadata("/home").expect("metadata");
    assert!(home.is_dir);
    assert_eq!(home.size, 0);
    assert!(home.inode > 0);
}

#[test]
fn write_read_and_metadata_roundtrip() {
    let mut fs = RamFs::new();
    fs.write("/home/note.txt", b"hello").expect("write");
    assert_eq!(fs.read("/home/note.txt"), Some(&b"hello"[..]));
    assert_eq!(fs.size("/home/note.txt"), Some(5));

    let meta = fs.metadata("/home/note.txt").expect("metadata");
    assert!(!meta.is_dir);
    assert_eq!(meta.size, 5);
    assert!(meta.mtime > 0);
    assert!(meta.inode > 0);

    // Normalised access to the same file.
    assert!(fs.exists("/home//./note.txt"));
    assert_eq!(fs.read("/home/../home/note.txt"), Some(&b"hello"[..]));

    // Overwrite keeps the inode, bumps mtime.
    fs.write("/home/note.txt", b"bye").expect("overwrite");
    let meta2 = fs.metadata("/home/note.txt").expect("metadata");
    assert_eq!(meta2.inode, meta.inode);
    assert!(meta2.mtime >= meta.mtime);
    assert_eq!(fs.read("/home/note.txt"), Some(&b"bye"[..]));
}

#[test]
fn append_extends_and_creates_files() {
    let mut fs = RamFs::new();
    fs.append("/tmp/log", b"line1\n").expect("append creates");
    fs.append("/tmp/log", b"line2\n").expect("append extends");
    assert_eq!(fs.read("/tmp/log"), Some(&b"line1\nline2\n"[..]));

    // append must not silently truncate at the size limit.
    let big = alloc_vec(MAX_FILE_SIZE);
    fs.write("/tmp/big", &big).expect("max size is allowed");
    assert_eq!(
        fs.append("/tmp/big", b"x"),
        Err(FsError::NoSpace),
        "append beyond the limit rejected"
    );
    assert_eq!(fs.size("/tmp/big"), Some(MAX_FILE_SIZE as u64));
}

fn alloc_vec(len: usize) -> Vec<u8> {
    vec![b'x'; len]
}

// ---------------------------------------------------------------------------
// mkdir / list / errors
// ---------------------------------------------------------------------------

#[test]
fn mkdir_and_list_nested_directories() {
    let mut fs = RamFs::new();
    fs.mkdir("/home/docs").expect("mkdir");
    fs.mkdir("/home/docs/sub").expect("nested mkdir");

    assert!(fs.is_dir("/home/docs/sub"));
    let names: Vec<String> = fs.list("/home").into_iter().map(|e| e.name).collect();
    assert!(names.contains(&String::from("docs")));
    let docs = fs
        .list("/home/docs")
        .into_iter()
        .find(|e| e.name == "sub")
        .expect("sub entry");
    assert!(docs.is_dir);
    assert_eq!(docs.size, 0);

    // Trailing slash and dot components are normalised.
    assert!(fs.is_dir("/home/docs/../docs/"));
    assert!(fs.exists("/home/docs/sub/."));
}

#[test]
fn mkdir_error_cases() {
    let mut fs = RamFs::new();
    assert_eq!(fs.mkdir("/home"), Err(FsError::Exists));
    assert_eq!(fs.mkdir("/"), Err(FsError::Exists));
    assert_eq!(fs.mkdir("/home/missing/child"), Err(FsError::NotFound));
    assert_eq!(fs.mkdir(""), Err(FsError::InvalidPath));

    fs.write("/home/file", b"x").expect("write file");
    assert_eq!(fs.mkdir("/home/file/child"), Err(FsError::NotADirectory));
    assert_eq!(
        fs.write("/home/file/child", b"x"),
        Err(FsError::NotADirectory)
    );
}

#[test]
fn write_and_read_error_cases() {
    let mut fs = RamFs::new();
    assert_eq!(fs.read("/nope"), None);
    assert_eq!(fs.read("/"), None, "directories are not readable");
    assert_eq!(fs.size("/nope"), None);
    assert_eq!(fs.metadata("/nope"), None);
    assert_eq!(fs.write("/nope/file", b"x"), Err(FsError::NotFound));
    assert_eq!(fs.write("/home", b"x"), Err(FsError::IsADirectory));
    assert_eq!(fs.write("", b"x"), Err(FsError::InvalidPath));
    assert_eq!(fs.append("/home", b"x"), Err(FsError::IsADirectory));

    let too_big = alloc_vec(MAX_FILE_SIZE + 1);
    assert_eq!(fs.write("/tmp/huge", &too_big), Err(FsError::NoSpace));
    fs.write("/tmp/exact", &alloc_vec(MAX_FILE_SIZE))
        .expect("64 KiB");
    assert_eq!(fs.size("/tmp/exact"), Some(MAX_FILE_SIZE as u64));
}

#[test]
fn remove_deletes_files_and_directory_trees() {
    let mut fs = RamFs::new();
    fs.write("/tmp/a", b"x").expect("write");
    fs.remove("/tmp/a").expect("remove file");
    assert!(!fs.exists("/tmp/a"));
    assert_eq!(fs.remove("/tmp/a"), Err(FsError::NotFound));

    fs.mkdir("/tmp/tree").expect("mkdir");
    fs.write("/tmp/tree/one", b"1").expect("write");
    fs.mkdir("/tmp/tree/sub").expect("mkdir");
    fs.write("/tmp/tree/sub/two", b"2").expect("write");
    fs.remove("/tmp/tree").expect("recursive remove");
    assert!(!fs.exists("/tmp/tree"));
    assert!(!fs.exists("/tmp/tree/sub/two"));

    assert_eq!(fs.remove("/"), Err(FsError::IsRoot));
    assert_eq!(fs.remove("/nope"), Err(FsError::NotFound));
}

#[test]
fn entry_limit_is_enforced() {
    let mut fs = RamFs::new();
    let mut created = 0usize;
    let mut result = Ok(());
    for i in 0..(MAX_ENTRIES + 10) {
        let path = format!("/tmp/f{i}");
        result = fs.write(&path, b"x");
        if result.is_ok() {
            created += 1;
        } else {
            break;
        }
    }
    assert_eq!(result, Err(FsError::NoSpace));
    assert_eq!(fs.entries(), MAX_ENTRIES);
    assert_eq!(created, MAX_ENTRIES - 3, "three pre-existing directories");
    assert_eq!(fs.dirs(), 4, "root, home, tmp, bin");
}

#[test]
fn rename_moves_files_and_subtrees() {
    let mut fs = RamFs::new();
    fs.write("/home/a.txt", b"data").expect("write");
    fs.rename("/home/a.txt", "/tmp/b.txt").expect("rename file");
    assert!(!fs.exists("/home/a.txt"));
    assert_eq!(fs.read("/tmp/b.txt"), Some(&b"data"[..]));

    fs.mkdir("/tmp/dir").expect("mkdir");
    fs.write("/tmp/dir/file", b"x").expect("write");
    fs.rename("/tmp/dir", "/home/moved").expect("rename dir");
    assert!(!fs.exists("/tmp/dir"));
    assert_eq!(fs.read("/home/moved/file"), Some(&b"x"[..]));

    fs.write("/tmp/exists", b"x").expect("write");
    assert_eq!(
        fs.rename("/home/moved/file", "/tmp/exists"),
        Err(FsError::Exists)
    );
    assert_eq!(fs.rename("/", "/x"), Err(FsError::IsRoot));
    assert_eq!(fs.rename("/nope", "/x"), Err(FsError::NotFound));
    assert_eq!(
        fs.rename("/home/moved", "/home/moved/inside"),
        Err(FsError::InvalidPath)
    );
    assert_eq!(
        fs.rename("/home/moved/file", "/missing/file"),
        Err(FsError::NotFound)
    );
}

// ---------------------------------------------------------------------------
// Command table and shell execution
// ---------------------------------------------------------------------------

#[test]
fn command_table_is_sorted_and_has_unique_names() {
    let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "COMMANDS must be alphabetical");
    names.dedup();
    assert_eq!(names.len(), COMMANDS.len(), "names must be unique");
    for command in COMMANDS {
        assert!(commands::lookup(command.name).is_some());
        assert!(!command.usage.is_empty());
        assert!(!command.summary.is_empty());
        assert!(command.name.is_ascii());
    }
    assert!(commands::lookup("does-not-exist").is_none());
}

#[test]
fn help_lists_all_commands_and_single_usage() {
    let mut shell = new_shell();
    let text = run_text(&mut shell, "help");
    for command in COMMANDS {
        assert!(
            text.contains(command.usage),
            "help output missing usage for {}",
            command.name
        );
    }
    assert!(text.contains("alphabetisch"));

    let text = run_text(&mut shell, "help write");
    assert!(text.contains("write FILE TEXT..."));
    assert!(text.contains("Datei"));

    let text = run_text(&mut shell, "help nope");
    assert!(text.contains("Kommando unbekannt"));
}

#[test]
fn basic_shell_commands() {
    let mut shell = new_shell();

    assert_eq!(run_text(&mut shell, "pwd"), "/\r\n");
    assert_eq!(run_text(&mut shell, "echo hallo welt"), "hallo welt\r\n");
    assert_eq!(run_text(&mut shell, "echo"), "\r\n");
    assert_eq!(run_text(&mut shell, "uname"), "rkos aarch64\r\n");
    assert_eq!(run(&mut shell, "clear").out, b"\x1b[2J\x1b[H");

    let version = run_text(&mut shell, "version");
    assert!(version.contains("rkos 0.1.0"));
    assert!(version.contains("aarch64"));
    assert!(version.contains("UEFI"));
}

#[test]
fn unknown_command_and_empty_line_do_not_panic() {
    let mut shell = new_shell();
    let text = run_text(&mut shell, "wat");
    assert!(text.contains("wat"));
    assert!(text.contains("help"));

    assert_eq!(run_text(&mut shell, ""), "");
    // Missing arguments must not panic.
    for line in ["cat", "touch", "mkdir", "rm", "mv", "write"] {
        let text = run_text(&mut shell, line);
        assert!(
            text.contains("usage"),
            "{line} should print usage: {text:?}"
        );
    }
}

#[test]
fn cd_pwd_and_relative_paths() {
    let mut shell = new_shell();
    run_text(&mut shell, "cd /tmp");
    assert_eq!(run_text(&mut shell, "pwd"), "/tmp\r\n");

    run_text(&mut shell, "write note.txt hallo welt");
    assert_eq!(run_text(&mut shell, "cat note.txt"), "hallo welt\r\n");
    assert_eq!(run_text(&mut shell, "cat /tmp/note.txt"), "hallo welt\r\n");

    run_text(&mut shell, "cd ..");
    assert_eq!(run_text(&mut shell, "pwd"), "/\r\n");
    assert_eq!(run_text(&mut shell, "cat /tmp/note.txt"), "hallo welt\r\n");

    run_text(&mut shell, "cd /missing");
    assert_eq!(run_text(&mut shell, "pwd"), "/\r\n");

    run_text(&mut shell, "cd /home/../tmp/./");
    assert_eq!(run_text(&mut shell, "pwd"), "/tmp\r\n");
}

#[test]
fn file_commands_via_shell() {
    let mut shell = new_shell();
    run_text(&mut shell, "mkdir /home/work");
    run_text(&mut shell, "write /home/work/a.txt zeile eins");
    run_text(&mut shell, "touch /home/work/b.txt");

    let ls = run_text(&mut shell, "ls /home/work");
    assert!(ls.contains("a.txt"));
    assert!(ls.contains("b.txt"));

    let long = run_text(&mut shell, "ls -l /home/work");
    assert!(long.contains("10  a.txt"), "size should be shown: {long:?}");
    assert!(long.contains("0  b.txt"));

    assert_eq!(
        run_text(&mut shell, "cat /home/work/a.txt"),
        "zeile eins\r\n"
    );

    run_text(&mut shell, "mv /home/work/a.txt /home/work/c.txt");
    assert_eq!(
        run_text(&mut shell, "cat /home/work/a.txt"),
        "cat: /home/work/a.txt: nicht gefunden\r\n"
    );
    assert_eq!(
        run_text(&mut shell, "cat /home/work/c.txt"),
        "zeile eins\r\n"
    );

    // rm without -r refuses directories, -r deletes the tree.
    let rm = run_text(&mut shell, "rm /home/work");
    assert!(rm.contains("ist ein Verzeichnis"));
    run_text(&mut shell, "rm -r /home/work");
    let files = run_text(&mut shell, "ls /home");
    assert!(!files.contains("work"));
}

#[test]
fn cat_errors_are_reported_without_panicking() {
    let mut shell = new_shell();
    assert!(run_text(&mut shell, "cat /nope").contains("nicht gefunden"));
    assert!(run_text(&mut shell, "cat /home").contains("ist ein Verzeichnis"));
    run_text(&mut shell, "mkdir /home/dir");
    assert!(run_text(&mut shell, "write /home/dir x").contains("ist ein Verzeichnis"));
}

#[test]
fn mem_and_uptime_report_context() {
    let mut shell = new_shell();
    shell.ctx.uptime_ms = || 12_345;
    assert_eq!(run_text(&mut shell, "uptime"), "up 12s\r\n");

    run_text(&mut shell, "write /tmp/f abc");
    let mem = run_text(&mut shell, "mem");
    assert!(mem.contains("Eintraege"));
    assert!(mem.contains("256"));
    assert!(mem.contains("UEFI-Pool"));
    assert!(mem.contains("3 Bytes"));
}

#[test]
fn uptime_prefers_the_platform_clock_over_the_io_counter() {
    let mut shell = new_shell();
    shell.ctx.uptime_ms = || 65_000;
    let mut io = MockIo {
        uptime: 5_000,
        ..Default::default()
    };
    shell.execute_line(&mut io, "uptime");
    assert_eq!(io.text(), "up 1m 5s\r\n");

    // Without a platform clock the TextIo counter is used.
    let mut shell = new_shell();
    let mut io = MockIo {
        uptime: 90_000,
        ..Default::default()
    };
    shell.execute_line(&mut io, "uptime");
    assert_eq!(io.text(), "up 1m 30s\r\n");
}

#[test]
fn date_uses_firmware_callback_when_available() {
    let mut shell = new_shell();
    assert_eq!(
        run_text(&mut shell, "date"),
        "keine RTC, Uptime 00:00:00\r\n"
    );

    shell.ctx.now = Some(|| DateInfo {
        year: 2026,
        month: 12,
        day: 3,
        hour: 13,
        minute: 43,
        second: 7,
    });
    assert_eq!(
        run_text(&mut shell, "date"),
        "Do 3. Dez 2026, 13:43:07 UTC (UTC+00:00)\r\n"
    );

    shell.ctx.now = Some(|| DateInfo {
        year: 0,
        month: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
    });
    assert!(run_text(&mut shell, "date").contains("keine RTC"));
}

#[test]
fn reboot_reports_when_unavailable() {
    let mut shell = new_shell();
    assert!(run_text(&mut shell, "reboot").contains("nicht verfuegbar"));
}

#[test]
fn reboot_reports_a_failed_syscall() {
    let mut shell = new_shell();
    shell.ctx.reboot = Some(|| Err(rkos_terminal::shell::RebootError::Unsupported));
    assert_eq!(
        run_text(&mut shell, "reboot"),
        "reboot: nicht unterstuetzt (ENOSYS)\r\n"
    );

    shell.ctx.reboot = Some(|| Err(rkos_terminal::shell::RebootError::Denied));
    assert!(run_text(&mut shell, "reboot").contains("keine Berechtigung (EPERM)"));
}

#[test]
#[should_panic(expected = "reboot-called")]
fn reboot_invokes_bootloader_callback() {
    let mut shell = new_shell();
    shell.ctx.reboot =
        Some(|| -> Result<(), rkos_terminal::shell::RebootError> { panic!("reboot-called") });
    let mut io = MockIo::default();
    shell.execute_line(&mut io, "reboot");
}

#[test]
fn all_command_output_is_ascii_with_crlf_lines() {
    let mut shell = new_shell();
    for line in [
        "help",
        "version",
        "pwd",
        "echo probe",
        "ls",
        "ls -l /",
        "mem",
        "uptime",
        "uname",
        "date",
        "cat /missing",
    ] {
        let io = run(&mut shell, line);
        assert!(io.out.is_ascii(), "{line} produced non-ASCII output");
        for (index, byte) in io.out.iter().enumerate() {
            if *byte == b'\n' {
                assert!(
                    index > 0 && io.out[index - 1] == b'\r',
                    "{line} has a bare LF at {index}"
                );
            }
        }
    }
}
