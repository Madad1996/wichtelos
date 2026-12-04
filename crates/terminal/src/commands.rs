//! Built-in shell commands and the command table.
//!
//! Every command is a plain function over [`ShellContext`] plus the [`TextIo`]
//! sink. [`COMMANDS`] is the single source of truth for the command set and is
//! used by [`crate::shell::Shell::execute_line`] through [`lookup`], as well as
//! by `help` for the alphabetical overview.
//!
//! Output is strictly ASCII with `\r\n` line endings. No command panics on
//! malformed input: bad arguments produce a short usage or error message.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::io::{write_str, write_u64, TextIo};
use crate::mount::MountError;
use crate::ramfs::{FsError, MAX_ENTRIES, MAX_FILE_SIZE};
use crate::shell::{Command, ShellContext};

/// Date and time supplied by the firmware through [`ShellContext::now`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateInfo {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// The full built-in command set, sorted alphabetically by name.
pub const COMMANDS: &[Command] = &[
    Command {
        name: "apps",
        usage: "apps",
        summary: "Startbare Programme in /apps auflisten",
        run: cmd_tools,
    },
    Command {
        name: "cat",
        usage: "cat FILE",
        summary: "Datei anzeigen",
        run: cmd_cat,
    },
    Command {
        name: "cd",
        usage: "cd [DIR]",
        summary: "Verzeichnis wechseln",
        run: cmd_cd,
    },
    Command {
        name: "clear",
        usage: "clear",
        summary: "Bildschirm leeren",
        run: cmd_clear,
    },
    Command {
        name: "date",
        usage: "date",
        summary: "Datum und Uhrzeit anzeigen",
        run: cmd_date,
    },
    Command {
        name: "dmesg",
        usage: "dmesg [OPTIONEN]",
        summary: "Kernel-Log anzeigen (Alias fuer rklog)",
        run: crate::log::cmd_rklog,
    },
    Command {
        name: "echo",
        usage: "echo [TEXT...]",
        summary: "Argumente ausgeben",
        run: cmd_echo,
    },
    Command {
        name: "fetch",
        usage: "fetch",
        summary: "Systemuebersicht anzeigen (fastfetch-Stil)",
        run: cmd_fetch,
    },
    Command {
        name: "help",
        usage: "help [COMMAND]",
        summary: "Kommandos anzeigen",
        run: cmd_help,
    },
    Command {
        name: "logs",
        usage: "logs [OPTIONEN]",
        summary: "Kernel-Log anzeigen (Alias fuer rklog)",
        run: crate::log::cmd_rklog,
    },
    Command {
        name: "ls",
        usage: "ls [-l] [PATH]",
        summary: "Verzeichnis auflisten",
        run: cmd_ls,
    },
    Command {
        name: "mem",
        usage: "mem",
        summary: "RAMFS-Statistik anzeigen",
        run: cmd_mem,
    },
    Command {
        name: "mkdir",
        usage: "mkdir DIR...",
        summary: "Verzeichnis anlegen",
        run: cmd_mkdir,
    },
    Command {
        name: "mv",
        usage: "mv SRC DST",
        summary: "Datei oder Verzeichnis verschieben",
        run: cmd_mv,
    },
    Command {
        name: "ping",
        usage: "ping IPV4 [TIMEOUT_MS]",
        summary: "ICMP-Echo an eine IPv4-Adresse",
        run: cmd_ping,
    },
    Command {
        name: "pwd",
        usage: "pwd",
        summary: "Arbeitsverzeichnis anzeigen",
        run: cmd_pwd,
    },
    Command {
        name: "reboot",
        usage: "reboot",
        summary: "System neu starten",
        run: cmd_reboot,
    },
    Command {
        name: "rklog",
        usage: "rklog [-f] [-n N] [--since HH:MM] [--boot] [-l LEVEL] [-s SYS] [-g PAT] [--json] [-c] [--save PATH]",
        summary: "Kernel-Ringpuffer (/dev/kmsg) lesen und speichern",
        run: crate::log::cmd_rklog,
    },
    Command {
        name: "rkpkg",
        usage: "rkpkg install FILE | list | info NAME | remove NAME",
        summary: "RKPK-Pakete installieren, auflisten, entfernen",
        run: cmd_rkpkg,
    },
    Command {
        name: "rm",
        usage: "rm [-r] FILE...",
        summary: "Datei loeschen",
        run: cmd_rm,
    },
    Command {
        name: "run",
        usage: "run NAME|PFAD [ARGS...]",
        summary: "ELF-Programm ausfuehren (auch ausserhalb /apps)",
        run: cmd_run,
    },
    Command {
        name: "tools",
        usage: "tools",
        summary: "Erkannte Programme in /apps auflisten",
        run: cmd_tools,
    },
    Command {
        name: "touch",
        usage: "touch FILE...",
        summary: "Datei anlegen oder Zeit aktualisieren",
        run: cmd_touch,
    },
    Command {
        name: "type",
        usage: "type NAME",
        summary: "Art eines Kommandos anzeigen (Builtin/extern)",
        run: cmd_type,
    },
    Command {
        name: "tz",
        usage: "tz [+-HH:MM]",
        summary: "Zeitzone anzeigen oder setzen (nur Sitzung)",
        run: cmd_tz,
    },
    Command {
        name: "uname",
        usage: "uname",
        summary: "Systemname und Architektur",
        run: cmd_uname,
    },
    Command {
        name: "uptime",
        usage: "uptime",
        summary: "Laufzeit anzeigen",
        run: cmd_uptime,
    },
    Command {
        name: "version",
        usage: "version",
        summary: "Version und Build-Info",
        run: cmd_version,
    },
    Command {
        name: "which",
        usage: "which NAME",
        summary: "Pfad eines externen Kommandos anzeigen",
        run: cmd_which,
    },
    Command {
        name: "write",
        usage: "write FILE TEXT...",
        summary: "Datei mit Text ueberschreiben",
        run: cmd_write,
    },
];

/// Look up a command by its exact name.
pub fn lookup(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == name)
}

// ---------------------------------------------------------------------------
// Small output helpers
// ---------------------------------------------------------------------------

fn eol(io: &mut dyn TextIo) {
    write_str(io, "\r\n");
}

fn write_spaces(io: &mut dyn TextIo, count: usize) {
    for _ in 0..count {
        io.write(b" ");
    }
}

fn write_padded(io: &mut dyn TextIo, text: &str, width: usize) {
    write_str(io, text);
    let len = text.len();
    if len < width {
        write_spaces(io, width - len);
    }
}

fn write_u64_padded(io: &mut dyn TextIo, value: u64, width: usize) {
    let mut buf = [0u8; 20];
    let mut start = buf.len();
    let mut n = value;
    if n == 0 {
        start -= 1;
        buf[start] = b'0';
    }
    while n > 0 {
        start -= 1;
        buf[start] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    let digits = buf.len() - start;
    if digits < width {
        write_spaces(io, width - digits);
    }
    io.write(&buf[start..]);
}

fn print_usage(io: &mut dyn TextIo, name: &str) {
    write_str(io, "usage: ");
    if let Some(command) = lookup(name) {
        write_str(io, command.usage);
    } else {
        write_str(io, name);
    }
    eol(io);
}

fn print_fs_error(io: &mut dyn TextIo, command: &str, path: &str, error: FsError) {
    print_error(io, command, path, error.as_str());
}

fn print_mount_error(io: &mut dyn TextIo, command: &str, path: &str, error: MountError) {
    print_error(io, command, path, error.as_str());
}

fn print_error(io: &mut dyn TextIo, command: &str, path: &str, text: &str) {
    write_str(io, command);
    write_str(io, ": ");
    write_str(io, path);
    write_str(io, ": ");
    write_str(io, text);
    eol(io);
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

// ---------------------------------------------------------------------------
// Overlay helpers: mounts (rw) on top of initramfs (ro) and the RAMFS (rw)
// ---------------------------------------------------------------------------

/// One row of `ls` output, collected from any filesystem.
struct LsEntry {
    name: String,
    is_dir: bool,
    size: u64,
}

/// Collect the `ls` rows of a directory on a mounted filesystem.
fn mount_list_entries(fs: &dyn crate::mount::MountFs, dir: &str) -> Vec<LsEntry> {
    let mut entries = Vec::new();
    for name in fs.list(dir) {
        let child = child_path(dir, &name);
        entries.push(LsEntry {
            is_dir: fs.is_dir(&child),
            size: fs.size(&child).unwrap_or(0),
            name,
        });
    }
    entries
}

/// Whether the mount layer provides `path` as a file (for "is not a directory").
fn mount_exists(ctx: &ShellContext, path: &str) -> bool {
    ctx.find_mount(path)
        .map_or(false, |mounted| mounted.fs.size(path).is_some())
}

/// Normalise a user-supplied path against the current directory.
///
/// This is pure string work (no filesystem lookup), so it can be used for both
/// the RAMFS and the initramfs.
fn resolve_path(ctx: &ShellContext, raw: &str) -> String {
    ctx.fs.resolve(raw, &ctx.cwd)
}

/// Whether the initramfs provides `path` as a file or directory.
fn initramfs_exists(ctx: &ShellContext, path: &str) -> bool {
    match ctx.initramfs {
        Some(ro) => ro.is_dir(path) || ro.read(path).is_some(),
        None => false,
    }
}

/// Whether creating or changing `path` must be refused as read-only.
///
/// A path is read-only when the initramfs provides it directly, or when its
/// parent directory comes from the initramfs. The shared root `/` is exempt:
/// `/home` and `/tmp` live in the RAMFS and must stay writable.
fn initramfs_read_only(ctx: &ShellContext, path: &str) -> bool {
    let Some(ro) = ctx.initramfs else {
        return false;
    };
    if ro.is_dir(path) || ro.read(path).is_some() {
        return true;
    }
    match parent_of(path) {
        Some(parent) if parent != "/" => ro.is_dir(&parent),
        _ => false,
    }
}

/// Parent directory of an absolute, normalised path.
fn parent_of(path: &str) -> Option<&str> {
    if path == "/" || path.is_empty() {
        return None;
    }
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => Some("/"),
        Some(index) => Some(&trimmed[..index]),
    }
}

/// Build a child path for an entry name inside `parent`.
fn child_path(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// Report a refused write on the read-only initramfs.
fn print_read_only(io: &mut dyn TextIo, command: &str, path: &str) {
    write_str(io, command);
    write_str(io, ": ");
    write_str(io, path);
    write_str(io, ": read-only filesystem");
    eol(io);
}

/// Report an operation the shell does not support across a mount boundary.
fn print_unsupported_mount(io: &mut dyn TextIo, command: &str, path: &str) {
    write_str(io, command);
    write_str(io, ": ");
    write_str(io, path);
    write_str(io, ": auf Mounts nicht unterstuetzt");
    eol(io);
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

pub fn cmd_help(io: &mut dyn TextIo, _ctx: &mut ShellContext, args: &[&str]) {
    if let Some(name) = args.first() {
        match lookup(name) {
            Some(command) => {
                write_str(io, command.name);
                write_str(io, ": ");
                write_str(io, command.summary);
                eol(io);
                write_str(io, "  usage: ");
                write_str(io, command.usage);
                eol(io);
            }
            None => {
                write_str(io, "help: ");
                write_str(io, name);
                write_str(io, ": Kommando unbekannt");
                eol(io);
            }
        }
        return;
    }
    write_str(io, "rkos Shell - Kommandos (alphabetisch):");
    eol(io);
    for command in COMMANDS {
        write_str(io, "  ");
        write_padded(io, command.usage, 24);
        write_str(io, command.summary);
        eol(io);
    }
    write_str(io, "Tipp: 'help KOMMANDO' zeigt die Usage.");
    eol(io);
}

pub fn cmd_version(io: &mut dyn TextIo, ctx: &mut ShellContext, _args: &[&str]) {
    let version = if ctx.version.is_empty() {
        "0.1.0"
    } else {
        ctx.version
    };
    write_str(io, "rkos ");
    write_str(io, version);
    eol(io);
    write_str(io, "Rust OS fuer AArch64 (ARM64)");
    eol(io);
    write_str(io, "Architektur: aarch64");
    eol(io);
    write_str(io, "Firmware: UEFI (EDK2), Bootloader");
    eol(io);
    write_str(io, "Build: no_std + alloc, Rust stable");
    eol(io);
}

pub fn cmd_clear(io: &mut dyn TextIo, _ctx: &mut ShellContext, _args: &[&str]) {
    io.write(b"\x1b[2J\x1b[H");
}

/// `fetch` - re-render the boot summary (fastfetch/neofetch style).
pub fn cmd_fetch(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if !args.is_empty() {
        write_str(io, "Usage: fetch\r\n");
        return;
    }
    crate::fetch::render(io, ctx);
}

pub fn cmd_echo(io: &mut dyn TextIo, _ctx: &mut ShellContext, args: &[&str]) {
    for (index, arg) in args.iter().enumerate() {
        if index > 0 {
            write_str(io, " ");
        }
        write_str(io, arg);
    }
    eol(io);
}

pub fn cmd_pwd(io: &mut dyn TextIo, ctx: &mut ShellContext, _args: &[&str]) {
    write_str(io, &ctx.cwd);
    eol(io);
}

pub fn cmd_cd(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let raw = args.first().copied().unwrap_or("~");
    let expanded = if raw == "~" {
        String::from("/home")
    } else if let Some(rest) = raw.strip_prefix("~/") {
        format!("/home/{rest}")
    } else {
        String::from(raw)
    };
    let target = resolve_path(ctx, &expanded);
    let mount_dir = ctx
        .find_mount(&target)
        .map_or(false, |mounted| mounted.fs.is_dir(&target))
        || crate::mount::is_mount_dir(ctx.mounts, &target);
    let initramfs_dir = ctx.initramfs.map_or(false, |ro| ro.is_dir(&target));
    if mount_dir || initramfs_dir || ctx.fs.is_dir(&target) {
        ctx.cwd = target;
    } else if initramfs_exists(ctx, &target) || ctx.fs.exists(&target) || mount_exists(ctx, &target)
    {
        write_str(io, "cd: ");
        write_str(io, &target);
        write_str(io, ": kein Verzeichnis");
        eol(io);
    } else {
        write_str(io, "cd: ");
        write_str(io, &target);
        write_str(io, ": nicht gefunden");
        eol(io);
    }
}

pub fn cmd_ls(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let mut long = false;
    let mut path: Option<&str> = None;
    for arg in args {
        if arg.len() > 1 && arg.starts_with('-') {
            if *arg == "-l" {
                long = true;
            } else {
                write_str(io, "ls: unbekannte Option: ");
                write_str(io, arg);
                eol(io);
                print_usage(io, "ls");
                return;
            }
        } else if path.is_none() {
            path = Some(arg);
        } else {
            write_str(io, "ls: zu viele Argumente");
            eol(io);
            print_usage(io, "ls");
            return;
        }
    }
    let target = match path {
        Some(path) => resolve_path(ctx, path),
        None => ctx.cwd.clone(),
    };

    // Mounts come first: they shadow initramfs and RAMFS below their prefix.
    if let Some(mounted) = ctx.find_mount(&target) {
        let mfs = mounted.fs;
        if mfs.is_dir(&target) {
            let mut entries = mount_list_entries(mfs, &target);
            for name in crate::mount::mount_children(ctx.mounts, &target) {
                if !entries.iter().any(|known| known.name == name) {
                    entries.push(LsEntry {
                        name,
                        is_dir: true,
                        size: 0,
                    });
                }
            }
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            for entry in entries {
                if long {
                    write_u64_padded(io, entry.size, 8);
                    write_str(io, "  ");
                }
                write_str(io, &entry.name);
                if entry.is_dir {
                    write_str(io, "/");
                }
                eol(io);
            }
            return;
        }
        if mfs.size(&target).is_some() {
            if long {
                write_u64_padded(io, mfs.size(&target).unwrap_or(0), 8);
                write_str(io, "  ");
            }
            write_str(io, basename(&target));
            eol(io);
            return;
        }
        print_fs_error(io, "ls", &target, FsError::NotFound);
        return;
    }

    let ro = ctx.initramfs;
    let ro_is_dir = ro.map_or(false, |ro| ro.is_dir(&target));
    let ro_is_file = ro.map_or(false, |ro| ro.read(&target).is_some());
    let ram_is_dir = ctx.fs.is_dir(&target);
    let ram_is_file = ctx.fs.is_file(&target);
    let mount_dir = crate::mount::is_mount_dir(ctx.mounts, &target);

    if ro_is_dir || ram_is_dir || mount_dir {
        // Overlay: entries from the initramfs first, then the RAMFS entries
        // that are not shadowed by them (so `ls /` still shows /home and /tmp).
        let mut entries: Vec<LsEntry> = Vec::new();
        if ro_is_dir {
            if let Some(ro) = ro {
                for name in ro.list(&target) {
                    let child = child_path(&target, &name);
                    let is_dir = ro.is_dir(&child);
                    let size = ro.size(&child).unwrap_or(0);
                    entries.push(LsEntry { name, is_dir, size });
                }
            }
        }
        if ram_is_dir {
            for entry in ctx.fs.list(&target) {
                if !entries.iter().any(|known| known.name == entry.name) {
                    entries.push(LsEntry {
                        name: entry.name,
                        is_dir: entry.is_dir,
                        size: entry.size,
                    });
                }
            }
        }
        // Mount points below this directory are virtual child directories.
        for name in crate::mount::mount_children(ctx.mounts, &target) {
            if !entries.iter().any(|known| known.name == name) {
                entries.push(LsEntry {
                    name,
                    is_dir: true,
                    size: 0,
                });
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            if long {
                write_u64_padded(io, entry.size, 8);
                write_str(io, "  ");
            }
            write_str(io, &entry.name);
            if entry.is_dir {
                write_str(io, "/");
            }
            eol(io);
        }
        return;
    }
    if ro_is_file || ram_is_file {
        if long {
            let size = ro
                .and_then(|ro| ro.size(&target))
                .or_else(|| ctx.fs.size(&target))
                .unwrap_or(0);
            write_u64_padded(io, size, 8);
            write_str(io, "  ");
        }
        write_str(io, basename(&target));
        eol(io);
        return;
    }
    print_fs_error(io, "ls", &target, FsError::NotFound);
}

pub fn cmd_cat(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let raw = match args.first() {
        Some(path) => *path,
        None => {
            write_str(io, "cat: FILE fehlt");
            eol(io);
            print_usage(io, "cat");
            return;
        }
    };
    let path = resolve_path(ctx, raw);
    // Mounts first: they shadow initramfs and RAMFS below their prefix.
    if let Some(mounted) = ctx.find_mount(&path) {
        if mounted.fs.is_dir(&path) {
            print_fs_error(io, "cat", &path, FsError::IsADirectory);
            return;
        }
        match mounted.fs.read(&path) {
            Some(content) => {
                io.write(&content);
                if !content.ends_with(b"\n") {
                    eol(io);
                }
            }
            None => print_fs_error(io, "cat", &path, FsError::NotFound),
        }
        return;
    }
    // Initramfs next: it shadows the RAMFS for files it provides.
    if let Some(ro) = ctx.initramfs {
        if let Some(content) = ro.read(&path) {
            io.write(content);
            if !content.ends_with(b"\n") {
                eol(io);
            }
            return;
        }
        if ro.is_dir(&path) {
            print_fs_error(io, "cat", &path, FsError::IsADirectory);
            return;
        }
    }
    if !ctx.fs.exists(&path) {
        print_fs_error(io, "cat", &path, FsError::NotFound);
        return;
    }
    if ctx.fs.is_dir(&path) {
        print_fs_error(io, "cat", &path, FsError::IsADirectory);
        return;
    }
    if let Some(content) = ctx.fs.read(&path) {
        io.write(&content);
        if !content.ends_with(b"\n") {
            eol(io);
        }
    }
}

pub fn cmd_touch(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if args.is_empty() {
        write_str(io, "touch: FILE fehlt");
        eol(io);
        print_usage(io, "touch");
        return;
    }
    for raw in args {
        let path = resolve_path(ctx, raw);
        if let Some(mounted) = ctx.find_mount(&path) {
            let mfs = mounted.fs;
            if mfs.is_dir(&path) {
                print_mount_error(io, "touch", &path, MountError::IsADirectory);
            } else if mfs.size(&path).is_none() {
                // `touch` creates a missing file as an empty file.
                if let Err(error) = mfs.write(&path, b"") {
                    print_mount_error(io, "touch", &path, error);
                }
            }
            continue;
        }
        if initramfs_read_only(ctx, &path) {
            print_read_only(io, "touch", &path);
            continue;
        }
        if let Err(error) = ctx.fs.touch(&path) {
            print_fs_error(io, "touch", &path, error);
        }
    }
}

pub fn cmd_mkdir(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if args.is_empty() {
        write_str(io, "mkdir: DIR fehlt");
        eol(io);
        print_usage(io, "mkdir");
        return;
    }
    for raw in args {
        let path = resolve_path(ctx, raw);
        if let Some(mounted) = ctx.find_mount(&path) {
            if let Err(error) = mounted.fs.mkdir(&path) {
                print_mount_error(io, "mkdir", &path, error);
            }
            continue;
        }
        if initramfs_read_only(ctx, &path) {
            print_read_only(io, "mkdir", &path);
            continue;
        }
        if let Err(error) = ctx.fs.mkdir(&path) {
            print_fs_error(io, "mkdir", &path, error);
        }
    }
}

pub fn cmd_rm(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let mut recursive = false;
    let mut files: Vec<&str> = Vec::new();
    for arg in args {
        if arg.len() > 1 && arg.starts_with('-') {
            let mut valid = true;
            for flag in arg[1..].chars() {
                match flag {
                    'r' | 'R' => recursive = true,
                    'f' => {}
                    _ => valid = false,
                }
            }
            if !valid {
                write_str(io, "rm: unbekannte Option: ");
                write_str(io, arg);
                eol(io);
                print_usage(io, "rm");
                return;
            }
        } else {
            files.push(arg);
        }
    }
    if files.is_empty() {
        write_str(io, "rm: FILE fehlt");
        eol(io);
        print_usage(io, "rm");
        return;
    }
    for raw in files {
        let path = resolve_path(ctx, raw);
        if let Some(mounted) = ctx.find_mount(&path) {
            let mfs = mounted.fs;
            if mfs.is_dir(&path) && !recursive {
                print_mount_error(io, "rm", &path, MountError::IsADirectory);
                write_str(io, "  (Verzeichnis nur mit 'rm -r' loeschen)");
                eol(io);
                continue;
            }
            if let Err(error) = mfs.remove(&path) {
                print_mount_error(io, "rm", &path, error);
            }
            continue;
        }
        if initramfs_read_only(ctx, &path) {
            print_read_only(io, "rm", &path);
            continue;
        }
        if ctx.fs.is_dir(&path) && !recursive {
            print_fs_error(io, "rm", &path, FsError::IsADirectory);
            write_str(io, "  (Verzeichnis nur mit 'rm -r' loeschen)");
            eol(io);
            continue;
        }
        if let Err(error) = ctx.fs.remove(&path) {
            print_fs_error(io, "rm", &path, error);
        }
    }
}

pub fn cmd_write(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if args.len() < 2 {
        write_str(io, "write: FILE und TEXT fehlen");
        eol(io);
        print_usage(io, "write");
        return;
    }
    let path = resolve_path(ctx, args[0]);
    let mut text = String::new();
    for (index, part) in args[1..].iter().enumerate() {
        if index > 0 {
            text.push(' ');
        }
        text.push_str(part);
    }
    if let Some(mounted) = ctx.find_mount(&path) {
        if let Err(error) = mounted.fs.write(&path, text.as_bytes()) {
            print_mount_error(io, "write", &path, error);
        }
        return;
    }
    if initramfs_read_only(ctx, &path) {
        print_read_only(io, "write", &path);
        return;
    }
    if let Err(error) = ctx.fs.write(&path, text.as_bytes()) {
        print_fs_error(io, "write", &path, error);
    }
}

pub fn cmd_mv(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if args.len() != 2 {
        write_str(io, "mv: SRC und DST fehlen");
        eol(io);
        print_usage(io, "mv");
        return;
    }
    let source = resolve_path(ctx, args[0]);
    let target = resolve_path(ctx, args[1]);
    if ctx.find_mount(&source).is_some() {
        print_unsupported_mount(io, "mv", &source);
        return;
    }
    if ctx.find_mount(&target).is_some() {
        print_unsupported_mount(io, "mv", &target);
        return;
    }
    if initramfs_read_only(ctx, &source) {
        print_read_only(io, "mv", &source);
        return;
    }
    if initramfs_read_only(ctx, &target) {
        print_read_only(io, "mv", &target);
        return;
    }
    // Moving into an existing directory means "keep the name".
    let destination = if ctx.fs.is_dir(&target) {
        format!("{}/{}", target, basename(&source))
    } else {
        target
    };
    if let Err(error) = ctx.fs.rename(&source, &destination) {
        write_str(io, "mv: ");
        write_str(io, &source);
        write_str(io, " -> ");
        write_str(io, &destination);
        write_str(io, ": ");
        write_str(io, error.as_str());
        eol(io);
    }
}

pub fn cmd_mem(io: &mut dyn TextIo, ctx: &mut ShellContext, _args: &[&str]) {
    write_str(io, "RAMFS-Statistik:");
    eol(io);
    write_str(io, "  Eintraege:     ");
    write_u64(io, ctx.fs.entries() as u64);
    write_str(io, " / ");
    write_u64(io, MAX_ENTRIES as u64);
    eol(io);
    write_str(io, "  Dateien:       ");
    write_u64(io, ctx.fs.files() as u64);
    eol(io);
    write_str(io, "  Verzeichnisse: ");
    write_u64(io, ctx.fs.dirs() as u64);
    eol(io);
    write_str(io, "  Belegt:        ");
    write_u64(io, ctx.fs.used_bytes());
    write_str(io, " Bytes");
    eol(io);
    write_str(io, "  Max. Datei:    ");
    write_u64(io, MAX_FILE_SIZE as u64);
    write_str(io, " Bytes");
    eol(io);
    write_str(io, "Hinweis: Das RAMFS liegt im UEFI-Pool (AllocatePool,");
    eol(io);
    write_str(io, "Boot Services). Inhalte gehen beim Reboot verloren.");
    eol(io);
}

/// Uptime source: the platform clock first, then the terminal backend, then
/// the timestamp captured when the session started.
fn current_uptime_ms(io: &dyn TextIo, ctx: &ShellContext) -> u64 {
    let from_clock = (ctx.uptime_ms)();
    if from_clock != 0 {
        return from_clock;
    }
    let from_io = io.uptime_ms();
    if from_io != 0 {
        return from_io;
    }
    ctx.boot_ts_ms
}

/// Wall-clock seconds since the Unix epoch, or 0 when there is no RTC.
///
/// `now_epoch` is the primary source; the legacy `now` hook (firmware
/// [`DateInfo`]) is converted to an epoch as a fallback.
fn current_epoch(ctx: &ShellContext) -> u64 {
    let epoch = (ctx.now_epoch)();
    if epoch != 0 {
        return epoch;
    }
    match ctx.now {
        Some(now) => crate::clock::date_info_to_epoch(&now()),
        None => 0,
    }
}

pub fn cmd_uptime(io: &mut dyn TextIo, ctx: &mut ShellContext, _args: &[&str]) {
    let ms = current_uptime_ms(io, ctx);
    write_str(io, &crate::clock::format_uptime(ms));
    eol(io);
}

pub fn cmd_uname(io: &mut dyn TextIo, _ctx: &mut ShellContext, _args: &[&str]) {
    write_str(io, "rkos aarch64");
    eol(io);
}

pub fn cmd_date(io: &mut dyn TextIo, ctx: &mut ShellContext, _args: &[&str]) {
    let epoch = current_epoch(ctx);
    if epoch == 0 {
        let ms = current_uptime_ms(io, ctx);
        write_str(io, "keine RTC, Uptime ");
        write_str(io, &crate::clock::format_hms(ms));
        eol(io);
        return;
    }
    write_str(
        io,
        &crate::clock::format_date(epoch, ctx.utc_offset_minutes, ctx.clock_24h, ctx.tz_label),
    );
    eol(io);
}

pub fn cmd_tz(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if args.is_empty() {
        write_str(io, "Zeitzone: ");
        write_str(
            io,
            &crate::clock::format_zone(ctx.utc_offset_minutes, ctx.tz_label),
        );
        write_str(io, ", ");
        write_str(io, if ctx.clock_24h { "24h" } else { "12h" });
        eol(io);
        return;
    }
    if args.len() > 1 {
        write_str(io, "tz: zu viele Argumente");
        eol(io);
        print_usage(io, "tz");
        return;
    }
    match crate::clock::parse_offset(args[0]) {
        Some(minutes) => {
            ctx.utc_offset_minutes = minutes;
            // A session override replaces the configured label with the one
            // derived from the new offset.
            ctx.tz_label = "";
            write_str(io, "Zeitzone gesetzt: ");
            write_str(io, &crate::clock::format_zone(minutes, ""));
            write_str(io, " (nur diese Sitzung)");
            eol(io);
            write_str(
                io,
                "dauerhaft: Einstellungen-App oder /disk/rkos/settings.conf",
            );
            eol(io);
        }
        None => {
            write_str(io, "tz: ungueltiger Offset: ");
            write_str(io, args[0]);
            eol(io);
            print_usage(io, "tz");
        }
    }
}

/// `tools` - list every automatically detected ELF program in the search path.
pub fn cmd_tools(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if !args.is_empty() {
        print_usage(io, "tools");
        return;
    }
    let tools = crate::tools::discover(ctx);
    if tools.is_empty() {
        write_str(io, "tools: keine ELF-Programme in ");
        for (index, path) in ctx.search_paths.iter().enumerate() {
            if index > 0 {
                write_str(io, ":");
            }
            write_str(io, path);
        }
        eol(io);
        return;
    }
    for tool in tools {
        write_padded(io, &tool.name, 16);
        write_str(io, &tool.path);
        eol(io);
    }
}

/// `which NAME` - path of an external tool (or "shell builtin").
pub fn cmd_which(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let Some(name) = args.first() else {
        write_str(io, "which: NAME fehlt");
        eol(io);
        print_usage(io, "which");
        return;
    };
    if is_builtin(name) {
        write_str(io, name);
        write_str(io, ": shell builtin");
        eol(io);
    } else if let Some(tool) = crate::tools::find(ctx, name) {
        write_str(io, &tool.path);
        eol(io);
    } else {
        write_str(io, "which: ");
        write_str(io, name);
        write_str(io, ": nicht gefunden");
        eol(io);
    }
}

/// `type NAME` - what actually runs (built-in wins over external).
pub fn cmd_type(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let Some(name) = args.first() else {
        write_str(io, "type: NAME fehlt");
        eol(io);
        print_usage(io, "type");
        return;
    };
    let builtin = is_builtin(name);
    let external = crate::tools::find(ctx, name);
    match (builtin, external) {
        (true, Some(tool)) => {
            write_str(io, name);
            write_str(io, " ist ein Shell-Builtin (extern: ");
            write_str(io, &tool.path);
            write_str(io, " wird nicht verwendet)");
            eol(io);
        }
        (true, None) => {
            write_str(io, name);
            write_str(io, " ist ein Shell-Builtin");
            eol(io);
        }
        (false, Some(tool)) => {
            write_str(io, name);
            write_str(io, " ist ");
            write_str(io, &tool.path);
            eol(io);
        }
        (false, None) => {
            write_str(io, "type: ");
            write_str(io, name);
            write_str(io, ": nicht gefunden");
            eol(io);
        }
    }
}

/// `run <NAME|PFAD> [ARGS...]` - start an ELF program.
///
/// A bare name is resolved through the PATH (`/apps` then `/disk/bin`,
/// `name`/`name.elf`); a value containing `/` is used as a path. Errors carry
/// the errno token (`ENOENT`, `ENOEXEC`, `EISDIR`).
pub fn cmd_run(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let Some(raw) = args.first() else {
        write_str(io, "run: PFAD oder NAME fehlt");
        eol(io);
        print_usage(io, "run");
        return;
    };
    let tool = match resolve_run_target(ctx, raw) {
        Ok(tool) => tool,
        Err(error) => {
            write_str(io, "run: ");
            if error == crate::shell::ExecError::NotFound && !raw.contains('/') {
                write_str(io, &missing_tool_message(ctx, raw));
            } else {
                write_str(io, raw);
                write_str(io, ": ");
                write_str(io, error.as_str());
            }
            eol(io);
            return;
        }
    };
    crate::shell::run_program(io, ctx, &tool, &args[1..]);
}

/// Message for `run <NAME>` when a bare name is in no search path.
///
/// Names the directories that were searched so a missing data disk is
/// obvious; BusyBox gets the concrete `/disk/bin/busybox` path.
fn missing_tool_message(ctx: &ShellContext, name: &str) -> String {
    if name == "busybox" || name == "busybox.elf" {
        return String::from(
            "busybox: nicht gefunden (/disk/bin/busybox) - Datenplatte fehlt oder ist nicht bestueckt (scripts/populate-data-disk.sh)",
        );
    }
    let mut tried = String::new();
    for (index, dir) in ctx.search_paths.iter().enumerate() {
        if index > 0 {
            tried.push_str(", ");
        }
        tried.push_str(dir);
        tried.push('/');
        tried.push_str(name);
        if !name.ends_with(".elf") {
            tried.push_str(".elf");
        }
    }
    if tried.is_empty() {
        format!("{name}: nicht gefunden")
    } else {
        format!("{name}: nicht gefunden ({tried})")
    }
}

/// Resolve `run`'s first argument: PATH name for bare names, absolute/relative
/// path otherwise.
fn resolve_run_target(
    ctx: &ShellContext,
    raw: &str,
) -> Result<crate::tools::Tool, crate::shell::ExecError> {
    if !raw.contains('/') {
        if let Some(tool) = crate::tools::find(ctx, raw) {
            return Ok(tool);
        }
        // Fall back to a program in the current directory.
        let path = resolve_path(ctx, raw);
        return run_target_at(ctx, raw, &path);
    }
    let path = resolve_path(ctx, raw);
    run_target_at(ctx, raw, &path)
}

fn run_target_at(
    ctx: &ShellContext,
    name: &str,
    path: &str,
) -> Result<crate::tools::Tool, crate::shell::ExecError> {
    if crate::tools::is_dir(ctx, path) {
        return Err(crate::shell::ExecError::IsDirectory);
    }
    if !crate::tools::exists(ctx, path) {
        return Err(crate::shell::ExecError::NotFound);
    }
    if !crate::tools::is_elf_file(ctx, path) {
        return Err(crate::shell::ExecError::NotExecutable);
    }
    Ok(crate::tools::Tool {
        name: crate::tools::tool_name(basename(path)),
        label: String::from(name),
        path: String::from(path),
    })
}

fn is_builtin(name: &str) -> bool {
    name == "cd" || lookup(name).is_some()
}

/// Parse `a.b.c.d` into four octets (no leading-zero magic, no hostnames).
fn parse_ipv4(text: &str) -> Option<[u8; 4]> {
    let mut parts = text.split('.');
    let mut octets = [0u8; 4];
    for (index, part) in (&mut parts).enumerate() {
        if index >= 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        let value: u16 = part.parse().ok()?;
        if value > 255 {
            return None;
        }
        octets[index] = value as u8;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(octets)
}

pub fn cmd_ping(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let Some(target) = args.first() else {
        write_str(io, "usage: ping IPV4 [TIMEOUT_MS]");
        eol(io);
        return;
    };
    let Some(ip) = parse_ipv4(target) else {
        write_str(io, "ping: ungueltige IPv4-Adresse: ");
        write_str(io, target);
        eol(io);
        return;
    };
    let timeout = args
        .get(1)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(2000);
    let Some(ping) = ctx.ping else {
        write_str(io, "ping: nicht verfuegbar (kein Hook)");
        eol(io);
        return;
    };
    match ping(ip, timeout) {
        Ok(rtt_ms) => {
            write_str(io, "ping ");
            write_str(io, target);
            write_str(io, ": ");
            write_u64(io, rtt_ms);
            write_str(io, " ms");
            eol(io);
        }
        Err(error) => {
            write_str(io, "ping ");
            write_str(io, target);
            write_str(io, ": ");
            write_str(io, error.as_str());
            eol(io);
        }
    }
}

pub fn cmd_reboot(io: &mut dyn TextIo, ctx: &mut ShellContext, _args: &[&str]) {
    let Some(reboot) = ctx.reboot else {
        write_str(io, "reboot: nicht verfuegbar (kein Hook)");
        eol(io);
        return;
    };
    // A successful reboot never returns; on failure the hook reports why.
    match reboot() {
        Ok(()) => {
            write_str(io, "reboot: Neustart angefordert");
            eol(io);
        }
        Err(error) => {
            write_str(io, "reboot: ");
            write_str(io, error.as_str());
            eol(io);
        }
    }
}

// ---------------------------------------------------------------------------
// rkpkg: RKPK packages on the data disk
// ---------------------------------------------------------------------------

/// `rkpkg install FILE | list | info NAME | remove NAME`.
///
/// Packages are installed below `/disk/apps/<name>/` and registered in
/// `/disk/pkg/db.tsv` (see `docs/RKPKG.md`). All filesystem access goes through
/// [`crate::pkgmgr::ShellPkgFs`], so the shell works on the process VFS and on
/// the RAMFS in host tests alike.
pub fn cmd_rkpkg(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    let Some(subcommand) = args.first() else {
        write_str(io, "rkpkg: Unterkommando fehlt");
        eol(io);
        print_usage(io, "rkpkg");
        return;
    };
    // Without the data disk every subcommand has the same clear answer.
    if !ctx.fs.is_dir("/disk") {
        write_str(io, "rkpkg: Datenplatte fehlt (/disk nicht eingebunden)");
        eol(io);
        return;
    }
    match *subcommand {
        "install" => {
            if args.len() != 2 {
                print_usage(io, "rkpkg");
                return;
            }
            let path = resolve_path(ctx, args[1]);
            if ctx.fs.is_dir(&path) {
                rkpkg_fail(io, &path, "ist ein Verzeichnis");
                return;
            }
            let bytes = match ctx.fs.read(&path) {
                Some(bytes) if !bytes.is_empty() => bytes,
                _ => {
                    rkpkg_fail(io, &path, "nicht gefunden");
                    return;
                }
            };
            if bytes.len() > rkos_pkg::manager::MAX_PACKAGE_SIZE {
                rkpkg_fail(
                    io,
                    &path,
                    &format!("Paket zu gross ({} Bytes)", bytes.len()),
                );
                return;
            }
            let now = current_epoch(ctx);
            let result = {
                let mut fs = crate::pkgmgr::ShellPkgFs::new(&mut ctx.fs);
                rkos_pkg::manager::install(&mut fs, &bytes, now)
            };
            match result {
                Ok(installed) => {
                    write_str(io, "rkpkg: ");
                    write_str(io, &installed.record.name);
                    write_str(io, " ");
                    write_str(io, &installed.record.version);
                    write_str(io, " installiert");
                    eol(io);
                    write_str(io, "  Ziel:  ");
                    write_str(io, &installed.record.root());
                    write_str(io, " (");
                    write_u64(io, installed.files as u64);
                    write_str(io, " Dateien, ");
                    write_u64(io, installed.bytes);
                    write_str(io, " Bytes)");
                    eol(io);
                    write_str(io, "  Start: run ");
                    write_str(io, &installed.record.entry_path());
                    eol(io);
                }
                Err(error) => rkpkg_fail(io, &path, &error.message()),
            }
        }
        "list" => {
            if args.len() != 1 {
                print_usage(io, "rkpkg");
                return;
            }
            let list = {
                let mut fs = crate::pkgmgr::ShellPkgFs::new(&mut ctx.fs);
                rkos_pkg::manager::list(&mut fs)
            };
            match list {
                Ok(packages) if packages.is_empty() => {
                    write_str(io, "rkpkg: keine Pakete installiert");
                    eol(io);
                }
                Ok(packages) => {
                    write_padded(io, "NAME", 18);
                    write_padded(io, "VERSION", 10);
                    write_padded(io, "EINTRAG", 28);
                    write_str(io, "INSTALLIERT");
                    eol(io);
                    for record in packages {
                        write_padded(io, &record.name, 18);
                        write_padded(io, &record.version, 10);
                        write_padded(io, &record.entry, 28);
                        write_str(io, &rkpkg_date(record.installed_at, ctx.utc_offset_minutes));
                        eol(io);
                    }
                }
                Err(error) => rkpkg_fail(io, "", &error.message()),
            }
        }
        "info" => {
            let Some(name) = args.get(1).filter(|_| args.len() == 2) else {
                print_usage(io, "rkpkg");
                return;
            };
            let info = {
                let mut fs = crate::pkgmgr::ShellPkgFs::new(&mut ctx.fs);
                rkos_pkg::manager::info(&mut fs, name)
            };
            match info {
                Ok(info) => {
                    write_str(io, "rkpkg: ");
                    write_str(io, &info.record.name);
                    write_str(io, " ");
                    write_str(io, &info.record.version);
                    eol(io);
                    if !info.desc.is_empty() {
                        write_str(io, "  Beschreibung: ");
                        write_str(io, &info.desc);
                        eol(io);
                    }
                    write_str(io, "  Eintrag:      ");
                    write_str(io, &info.record.entry);
                    eol(io);
                    if let Some(icon) = &info.icon {
                        write_str(io, "  Icon:         ");
                        write_str(io, icon);
                        eol(io);
                    }
                    write_str(io, "  Start:        run ");
                    write_str(io, &info.record.entry_path());
                    eol(io);
                    write_str(io, "  Installiert:  ");
                    write_str(io, &rkpkg_date(info.record.installed_at, ctx.utc_offset_minutes));
                    eol(io);
                    write_str(io, "  Groesse:      ");
                    write_u64(io, info.bytes);
                    write_str(io, " Bytes in ");
                    write_u64(io, info.files as u64);
                    write_str(io, " Dateien");
                    eol(io);
                    if !info.sha256.is_empty() {
                        write_str(io, "  SHA-256:      ");
                        write_str(io, &info.sha256);
                        eol(io);
                    }
                }
                Err(error) => rkpkg_fail(io, "", &error.message()),
            }
        }
        "remove" => {
            let Some(name) = args.get(1).filter(|_| args.len() == 2) else {
                print_usage(io, "rkpkg");
                return;
            };
            let result = {
                let mut fs = crate::pkgmgr::ShellPkgFs::new(&mut ctx.fs);
                rkos_pkg::manager::remove(&mut fs, name)
            };
            match result {
                Ok(record) => {
                    write_str(io, "rkpkg: ");
                    write_str(io, &record.name);
                    write_str(io, " entfernt");
                    eol(io);
                }
                Err(error) => rkpkg_fail(io, "", &error.message()),
            }
        }
        other => {
            write_str(io, "rkpkg: unbekanntes Unterkommando: ");
            write_str(io, other);
            eol(io);
            print_usage(io, "rkpkg");
        }
    }
}

fn rkpkg_fail(io: &mut dyn TextIo, context: &str, message: &str) {
    write_str(io, "rkpkg: ");
    if !context.is_empty() {
        write_str(io, context);
        write_str(io, ": ");
    }
    write_str(io, message);
    eol(io);
}

/// Compact install date: `2026-12-04 11:30:00`, or `-` without an RTC.
fn rkpkg_date(epoch_seconds: u64, utc_offset_minutes: i32) -> String {
    if epoch_seconds == 0 {
        return String::from("-");
    }
    crate::clock::format_timestamp_ms(epoch_seconds.saturating_mul(1000), utc_offset_minutes)
}
