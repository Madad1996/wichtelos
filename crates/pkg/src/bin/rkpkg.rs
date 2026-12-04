//! Host tool: `rkpkg` — build and inspect RKPK application packages.
//!
//! ```text
//! rkpkg build <dir> --out <file.rkpk> --name <name> --version <ver>
//!             [--entry <rel-path>] [--desc <text>] [--icon <rel-path>]
//! rkpkg check <file.rkpk>
//! ```
//!
//! `build` packs every regular file below `<dir>` (package path is the path
//! relative to `<dir>`, prefixed with `/`) and adds `/MANIFEST` with the SHA-256
//! over all payloads. `check` validates magic/CRC/SHA-256 and prints the
//! manifest, i.e. what the on-device `rkpkg install` would see.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rkos_pkg::manifest::{self, Manifest};
use rkos_pkg::manager;
use rkos_pkg::{BuildEntry, EntryKind, Pkg};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("rkpkg: {message}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> &'static str {
    "usage:\n  rkpkg build <dir> --out <file.rkpk> --name <name> --version <ver>\n                [--entry <rel-path>] [--desc <text>] [--icon <rel-path>]\n  rkpkg check <file.rkpk>"
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(command) = args.first() else {
        return Err(usage().into());
    };
    match command.as_str() {
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        "build" => build(&args[1..]),
        "check" | "info" => check(&args[1..]),
        other => Err(format!("unknown command {other}\n{}", usage())),
    }
}

fn build(args: &[String]) -> Result<(), String> {
    let mut root: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut entry: Option<String> = None;
    let mut desc = String::new();
    let mut icon: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].clone();
        match arg.as_str() {
            "--out" | "-o" => out = Some(PathBuf::from(take(args, &mut index, "--out")?)),
            "--name" => name = Some(take(args, &mut index, "--name")?),
            "--version" => version = Some(take(args, &mut index, "--version")?),
            "--entry" => entry = Some(take(args, &mut index, "--entry")?),
            "--desc" => desc = take(args, &mut index, "--desc")?,
            "--icon" => icon = Some(take(args, &mut index, "--icon")?),
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => {
                if root.is_some() {
                    return Err(String::from("only one root directory is supported"));
                }
                root = Some(PathBuf::from(other));
            }
        }
        index += 1;
    }
    let root = root.ok_or("missing root directory")?;
    let out = out.ok_or("missing --out")?;
    let name = name.ok_or("missing --name")?;
    let version = version.ok_or("missing --version")?;
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }

    let mut files: Vec<(String, Vec<u8>, bool, bool)> = Vec::new();
    walk(&root, "", &mut files)?;

    // Default entry: the single file in the package, or `bin/<name>`/`<name>`.
    let entry = match entry {
        Some(entry) => entry,
        None => infer_entry(&files, &name)?,
    };

    let entries: Vec<BuildEntry<'_>> = files
        .iter()
        .map(|(path, data, executable, read_only)| BuildEntry {
            path,
            data,
            kind: EntryKind::File,
            executable: *executable,
            read_only: *read_only,
        })
        .collect();
    let spec = Manifest {
        name,
        version,
        desc,
        entry,
        icon,
        sha256: String::new(),
    };
    let image = manager::build_package(&entries, &spec).map_err(|error| error.message())?;
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| format!("mkdir: {error}"))?;
        }
    }
    fs::write(&out, &image).map_err(|error| format!("write {}: {error}", out.display()))?;
    let pkg = Pkg::open(&image).map_err(|error| format!("built package invalid: {error:?}"))?;
    let manifest = Manifest::parse(
        pkg.lookup(rkos_pkg::MANIFEST_PATH)
            .ok_or("built package has no manifest")?,
    )
    .map_err(|error| format!("built manifest invalid: {error}"))?;
    println!(
        "{}: {} bytes, {} files, name={} version={} entry={} sha256={}",
        out.display(),
        image.len(),
        files.len(),
        manifest.name,
        manifest.version,
        manifest.entry,
        manifest.sha256
    );
    Ok(())
}

fn take(args: &[String], index: &mut usize, option: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{option} needs a value"))
}

fn infer_entry(files: &[(String, Vec<u8>, bool, bool)], name: &str) -> Result<String, String> {
    let candidates: Vec<&str> = files
        .iter()
        .filter(|(_, data, _, _)| data.starts_with(b"\x7fELF"))
        .map(|(path, _, _, _)| path.as_str())
        .collect();
    if candidates.len() == 1 {
        return Ok(candidates[0].trim_start_matches('/').to_string());
    }
    for wanted in [format!("/bin/{name}"), format!("/bin/{name}.elf"), format!("/{name}")] {
        if files.iter().any(|(path, _, _, _)| *path == wanted) {
            return Ok(wanted.trim_start_matches('/').to_string());
        }
    }
    Err(String::from(
        "cannot infer --entry (no unique ELF); pass --entry <rel-path>",
    ))
}

fn check(args: &[String]) -> Result<(), String> {
    let path = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .ok_or("missing package file")?;
    let bytes = fs::read(path).map_err(|error| format!("read {path}: {error}"))?;
    let pkg = Pkg::open(&bytes).map_err(|error| format!("invalid package: {error:?}"))?;
    println!(
        "{path}: OK, {} entries, {} payload bytes, {} total bytes",
        pkg.entries().len(),
        pkg.data_len(),
        pkg.len()
    );
    let manifest = pkg
        .lookup(rkos_pkg::MANIFEST_PATH)
        .ok_or("no /MANIFEST in package")?;
    let manifest = Manifest::parse(manifest).map_err(|error| format!("bad manifest: {error}"))?;
    let digest = manifest::package_digest(&pkg);
    println!("  name:    {}", manifest.name);
    println!("  version: {}", manifest.version);
    println!("  desc:    {}", manifest.desc);
    println!("  entry:   {} -> /disk/apps/{}/{}", manifest.entry, manifest.name, manifest.entry);
    if let Some(icon) = &manifest.icon {
        println!("  icon:    {icon}");
    }
    println!(
        "  sha256:  {} ({})",
        manifest.sha256,
        if manifest.verify(&digest) {
            "OK"
        } else {
            "MISMATCH"
        }
    );
    if !manifest.verify(&digest) {
        return Err(String::from("payload checksum mismatch"));
    }
    for entry in pkg.entries() {
        println!("  {:?} {}", entry.kind, entry.name);
    }
    Ok(())
}

fn walk(
    root: &Path,
    prefix: &str,
    out: &mut Vec<(String, Vec<u8>, bool, bool)>,
) -> Result<(), String> {
    let entries = fs::read_dir(root).map_err(|error| format!("read_dir: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read_dir: {error}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "MANIFEST" && prefix.is_empty() {
            return Err(String::from(
                "root directory contains MANIFEST; the manifest is generated",
            ));
        }
        let path = format!("{prefix}/{name}");
        let metadata = fs::symlink_metadata(entry.path())
            .map_err(|error| format!("stat {path}: {error}"))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("symlink not allowed: {path}"));
        }
        if metadata.is_dir() {
            walk(&entry.path(), &path, out)?;
        } else if metadata.is_file() {
            let data = fs::read(entry.path()).map_err(|error| format!("read {path}: {error}"))?;
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                metadata.permissions().mode()
            };
            #[cfg(not(unix))]
            let mode = 0o644u32;
            out.push((path, data, mode & 0o111 != 0, mode & 0o222 == 0));
        }
    }
    Ok(())
}
