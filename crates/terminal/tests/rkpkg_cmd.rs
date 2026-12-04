//! End-to-end host tests for the `rkpkg` shell command on the RAMFS.
//!
//! The command, the shell filesystem adapter and the package manager run
//! exactly as in the OS; only the backing filesystem is the in-memory RAMFS
//! instead of the FAT32 data disk.

use rkos_pkg::manifest::Manifest;
use rkos_pkg::manager;
use rkos_pkg::BuildEntry;
use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::shell::{Shell, ShellContext};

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
        String::from_utf8(self.out.clone()).unwrap()
    }
}

fn run(shell: &mut Shell, line: &str) -> String {
    let mut io = MockIo::default();
    shell.execute_line(&mut io, line);
    io.text()
}

fn demo_package(sha: Option<&str>) -> Vec<u8> {
    let spec = Manifest {
        name: String::from("demo"),
        version: String::from("1.0"),
        desc: String::from("Demo App"),
        entry: String::from("bin/demo.elf"),
        icon: None,
        sha256: String::new(),
    };
    let files = [
        BuildEntry::executable("/bin/demo.elf", b"\x7fELFdemo"),
        BuildEntry::file("/README", b"readme\n"),
    ];
    match sha {
        None => manager::build_package(&files, &spec).unwrap(),
        Some(_) => {
            let manifest = Manifest {
                sha256: "00".repeat(32),
                ..spec
            };
            let manifest_bytes = rkos_pkg::manifest::encode(&manifest);
            rkos_pkg::Pkg::build(&[
                BuildEntry::file("/bin/demo.elf", b"\x7fELFdemo"),
                BuildEntry::file("/MANIFEST", &manifest_bytes),
            ])
            .unwrap()
        }
    }
}

fn shell_with_disk() -> Shell {
    let mut ctx = ShellContext::new(0, String::new());
    ctx.fs.mkdir("/disk").expect("mkdir /disk");
    Shell::new(ctx)
}

#[test]
fn install_list_info_remove_through_the_shell() {
    let mut shell = shell_with_disk();
    let image = demo_package(None);
    shell
        .ctx
        .fs
        .write("/disk/demo.rkpk", &image)
        .expect("write package");

    let out = run(&mut shell, "rkpkg install /disk/demo.rkpk");
    assert!(out.contains("rkpkg: demo 1.0 installiert"), "output: {out}");
    assert!(
        out.contains("Start: run /disk/apps/demo/bin/demo.elf"),
        "output: {out}"
    );
    assert!(shell.ctx.fs.is_file("/disk/apps/demo/bin/demo.elf"));
    assert!(shell.ctx.fs.is_file("/disk/apps/demo/MANIFEST"));

    let out = run(&mut shell, "rkpkg list");
    assert!(out.contains("NAME"), "output: {out}");
    assert!(out.contains("demo"), "output: {out}");
    assert!(out.contains("1.0"), "output: {out}");
    assert!(out.contains("bin/demo.elf"), "output: {out}");

    let out = run(&mut shell, "rkpkg info demo");
    assert!(out.contains("Beschreibung: Demo App"), "output: {out}");
    assert!(out.contains("Installiert:  -"), "output: {out}");
    assert!(out.contains("SHA-256:"), "output: {out}");

    let out = run(&mut shell, "rkpkg remove demo");
    assert!(out.contains("rkpkg: demo entfernt"), "output: {out}");
    assert!(!shell.ctx.fs.exists("/disk/apps/demo"));
    let out = run(&mut shell, "rkpkg list");
    assert!(out.contains("keine Pakete installiert"), "output: {out}");
    let out = run(&mut shell, "rkpkg info demo");
    assert!(out.contains("demo: nicht gefunden"), "output: {out}");
}

#[test]
fn second_install_is_refused() {
    let mut shell = shell_with_disk();
    let image = demo_package(None);
    shell.ctx.fs.write("/disk/demo.rkpk", &image).unwrap();
    run(&mut shell, "rkpkg install /disk/demo.rkpk");
    let out = run(&mut shell, "rkpkg install /disk/demo.rkpk");
    assert!(out.contains("schon installiert"), "output: {out}");
    // Still exactly one registry entry.
    let registry = shell.ctx.fs.read("/disk/pkg/db.tsv").unwrap();
    let text = String::from_utf8(registry).unwrap();
    assert_eq!(text.matches("demo\t").count(), 1, "registry: {text}");
}

#[test]
fn checksum_error_creates_no_files() {
    let mut shell = shell_with_disk();
    let image = demo_package(Some("wrong"));
    shell.ctx.fs.write("/disk/broken.rkpk", &image).unwrap();
    let out = run(&mut shell, "rkpkg install /disk/broken.rkpk");
    assert!(out.contains("Pruefsumme falsch"), "output: {out}");
    assert!(!shell.ctx.fs.exists("/disk/apps/demo"));
    assert!(!shell.ctx.fs.exists("/disk/pkg/db.tsv"));
}

#[test]
fn missing_data_disk_is_reported_without_panic() {
    let mut shell = Shell::new(ShellContext::new(0, String::new()));
    for line in ["rkpkg list", "rkpkg info demo", "rkpkg remove demo", "rkpkg install /x.rkpk"] {
        let out = run(&mut shell, line);
        assert!(
            out.contains("Datenplatte fehlt (/disk nicht eingebunden)"),
            "line {line:?} output: {out}"
        );
    }
}

#[test]
fn unknown_subcommand_and_missing_arguments_show_usage() {
    let mut shell = shell_with_disk();
    let out = run(&mut shell, "rkpkg");
    assert!(out.contains("Unterkommando fehlt"), "output: {out}");
    assert!(out.contains("usage: rkpkg"), "output: {out}");
    let out = run(&mut shell, "rkpkg frobnicate");
    assert!(out.contains("unbekanntes Unterkommando"), "output: {out}");
    let out = run(&mut shell, "rkpkg install");
    assert!(out.contains("usage: rkpkg"), "output: {out}");
}
