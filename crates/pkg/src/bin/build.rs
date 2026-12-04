//! Host tool: build an RKPK package from a directory tree.
//!
//! usage: rkos-pkg-build --out build/apps/system.rkos <root-dir>

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rkos_pkg::{build, BuildEntry, EntryKind};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("rkos-pkg-build: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let mut out: Option<PathBuf> = None;
    let mut root: Option<PathBuf> = None;
    let mut check: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("usage: rkos-pkg-build --out FILE <root-dir>");
                println!("       rkos-pkg-build --check FILE");
                return Ok(());
            }
            "--out" | "-o" => out = Some(PathBuf::from(args.next().ok_or("--out needs a path")?)),
            "--check" => check = Some(PathBuf::from(args.next().ok_or("--check needs a path")?)),
            other if other.starts_with("--out=") => {
                out = Some(PathBuf::from(&other["--out=".len()..]))
            }
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => {
                if root.is_some() {
                    return Err("only one root directory is supported".into());
                }
                root = Some(PathBuf::from(other));
            }
        }
    }
    if let Some(path) = check {
        let bytes = fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
        let pkg =
            rkos_pkg::Pkg::open(&bytes).map_err(|error| format!("invalid package: {error:?}"))?;
        println!(
            "{}: OK, {} entries, {} data bytes",
            path.display(),
            pkg.entries().len(),
            pkg.data_len()
        );
        for entry in pkg.entries() {
            println!("  {:?} {}", entry.kind, entry.name);
        }
        return Ok(());
    }
    let out = out.ok_or("missing --out")?;
    let root = root.ok_or("missing root directory")?;
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }

    let mut files: Vec<(String, Vec<u8>, bool, bool)> = Vec::new();
    walk(&root, "", &mut files)?;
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
    let image = build(&entries).map_err(|error| format!("build failed: {error:?}"))?;
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("mkdir: {error}"))?;
    }
    fs::write(&out, &image).map_err(|error| format!("write {}: {error}", out.display()))?;
    println!(
        "{}: {} bytes, {} files",
        out.display(),
        image.len(),
        files.len()
    );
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
        let path = format!("{prefix}/{name}");
        let metadata = entry.metadata().map_err(|error| format!("stat: {error}"))?;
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
