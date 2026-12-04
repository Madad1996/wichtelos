//! Host tool: build a rkos ustar initramfs (`apps.rkos`).
//!
//! ```sh
//! rkos-initramfs-build --out build/apps.rkos \
//!     /bin/terminal.elf=crates/apps/.../terminal.elf \
//!     /bin/sysinfo.elf=... \
//!     /bin/files.elf=... \
//!     /etc/motd=build/apps/motd
//! ```
//!
//! Each argument is `DEST=SOURCE`. `DEST` is the path inside the archive; a
//! leading slash is accepted and normalised away. Arguments ending in `.elf`
//! are stored with mode 0755, everything else with 0644.
//!
//! The archive format is plain POSIX ustar (512-byte blocks, no compression).
//! The kernel and the host tests use the same writer through the library, so
//! the tool contains no archive logic of its own.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use rkos_initramfs::{build, ArchiveEntry};

const USAGE: &str = "\
usage: rkos-initramfs-build --out FILE [DEST=SOURCE ...]

  DEST    path inside the image, e.g. /bin/terminal.elf
  SOURCE  host file to embed

Example:
  rkos-initramfs-build --out build/apps.rkos \\
      /bin/terminal.elf=build/apps/terminal.elf \\
      /bin/sysinfo.elf=build/apps/sysinfo.elf \\
      /bin/files.elf=build/apps/files.elf \\
      /etc/motd=build/apps/motd
";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("rkos-initramfs-build: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut out: Option<PathBuf> = None;
    let mut specs: Vec<String> = Vec::new();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            "--out" | "-o" => {
                out = Some(PathBuf::from(args.next().ok_or("--out needs a file name")?));
            }
            other if other.starts_with("--out=") => {
                out = Some(PathBuf::from(&other["--out=".len()..]));
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other}\n{USAGE}"));
            }
            other => specs.push(other.to_string()),
        }
    }
    let out = out.ok_or_else(|| format!("missing --out\n{USAGE}"))?;
    if specs.is_empty() {
        return Err(format!("no DEST=SOURCE arguments\n{USAGE}"));
    }

    // Read all sources first: the archive holds borrowed slices.
    let mut sources: Vec<(String, Vec<u8>)> = Vec::new();
    for spec in &specs {
        let (dest, source) = spec
            .split_once('=')
            .ok_or_else(|| format!("expected DEST=SOURCE, got {spec:?}"))?;
        if dest.is_empty() {
            return Err(format!("empty destination in {spec:?}"));
        }
        let data = fs::read(source).map_err(|e| format!("cannot read {source}: {e}"))?;
        if data.len() > rkos_initramfs::MAX_ARCHIVE_SIZE {
            return Err(format!("{source} is larger than the 16 MiB limit"));
        }
        sources.push((dest.to_string(), data));
    }

    let entries: Vec<ArchiveEntry<'_>> = sources
        .iter()
        .map(|(dest, data)| {
            if dest.ends_with(".elf") {
                ArchiveEntry::executable(dest, data)
            } else {
                ArchiveEntry::file(dest, data)
            }
        })
        .collect();
    let image = build(&entries);
    if image.len() > rkos_initramfs::MAX_ARCHIVE_SIZE {
        return Err(format!(
            "archive is {} bytes, larger than the 16 MiB limit",
            image.len()
        ));
    }
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("cannot create {parent:?}: {e}"))?;
        }
    }
    fs::write(&out, &image).map_err(|e| format!("cannot write {out:?}: {e}"))?;
    println!(
        "initramfs: {} ({} entries, {} bytes)",
        out.display(),
        sources.len(),
        image.len()
    );
    Ok(())
}
