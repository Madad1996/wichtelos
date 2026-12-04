//! `rkpkg`: local package manager for RKPK application packages.
//!
//! Installs `.rkpk` files from the FAT data disk into `/disk/apps/<name>/` and
//! keeps a small text registry at `/disk/pkg/db.tsv`. Everything goes through
//! the [`PackageFs`] trait so the same code runs on the host (mock filesystem,
//! see `crates/pkg/tests/manager.rs`) and in the OS behind the kernel VFS.
//!
//! # Layout
//!
//! ```text
//! /disk/pkg/db.tsv          registry, one line per package
//! /disk/pkg/db.tsv.tmp      temporary file for the atomic rename
//! /disk/apps/<name>/...     installed package tree
//! ```
//!
//! # Safety
//!
//! * the manifest is validated and the SHA-256 over all payloads is checked
//!   before anything is written;
//! * entry paths are rejected when they contain `..`, `.`, `//` or are not
//!   canonical (see [`crate::Pkg::open`]);
//! * per-file size and package size are bounded ([`MAX_FILE_SIZE`],
//!   [`MAX_PACKAGE_SIZE`]);
//! * installation stages into `/disk/apps/.rkpkg-<name>` and only renames it to
//!   the final name when every file is on disk and synced; on any error the
//!   staging tree is removed again;
//! * the registry is written to a temp file, `fsync`ed and renamed; if that
//!   fails the freshly installed tree is removed again.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::manifest::{self, Manifest, ManifestError, MANIFEST_PATH};
use crate::sha256::{hex, DIGEST_SIZE};
use crate::{EntryKind, Pkg, PkgError};

/// Root directory of installed applications on the data disk.
pub const APPS_ROOT: &str = "/disk/apps";
/// Directory that holds the package registry.
pub const REGISTRY_DIR: &str = "/disk/pkg";
/// Registry file (tab-separated, one line per package).
pub const REGISTRY_PATH: &str = "/disk/pkg/db.tsv";
/// Temporary registry file used for the atomic rename.
pub const REGISTRY_TMP: &str = "/disk/pkg/db.tsv.tmp";
/// Prefix of the staging directory inside [`APPS_ROOT`].
pub const STAGING_PREFIX: &str = ".rkpkg-";
/// Largest accepted payload file (32 MiB).
pub const MAX_FILE_SIZE: usize = 32 * 1024 * 1024;
/// Largest accepted package file (32 MiB).
pub const MAX_PACKAGE_SIZE: usize = 32 * 1024 * 1024;
/// Fallback install quota when the filesystem cannot report free space.
pub const DEFAULT_QUOTA: u64 = 64 * 1024 * 1024;
/// Extra headroom required beyond the payload (directories, registry, slack).
pub const SPACE_MARGIN: u64 = 4096;
/// Depth limit for recursive walks (defensive).
const MAX_DEPTH: usize = 32;

/// Filesystem errors surfaced by [`PackageFs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    NotFound,
    Exists,
    IsDirectory,
    NotADirectory,
    NoSpace,
    Io,
    Unsupported,
}

/// Minimal filesystem used by the package manager.
///
/// All paths are absolute and normalised. Implementations may use interior
/// mutability or real syscalls; the installer only needs these primitives.
pub trait PackageFs {
    /// Whether `path` exists (file or directory).
    fn exists(&mut self, path: &str) -> bool;
    /// Whether `path` exists and is a directory.
    fn is_dir(&mut self, path: &str) -> bool;
    /// Size of a regular file.
    fn file_size(&mut self, path: &str) -> Option<u64>;
    /// Complete file contents.
    fn read(&mut self, path: &str) -> Result<Vec<u8>, FsError>;
    /// Create or replace a file.
    fn write(&mut self, path: &str, data: &[u8]) -> Result<(), FsError>;
    /// Create one directory (parent must exist).
    fn mkdir(&mut self, path: &str) -> Result<(), FsError>;
    /// Remove a regular file.
    fn remove_file(&mut self, path: &str) -> Result<(), FsError>;
    /// Remove an empty directory.
    fn remove_dir(&mut self, path: &str) -> Result<(), FsError>;
    /// Rename a file or directory (replacing an existing target).
    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError>;
    /// Base names of the entries in `dir`.
    fn list(&mut self, dir: &str) -> Result<Vec<String>, FsError>;
    /// Flush one file (or directory) to stable storage.
    ///
    /// The default is a no-op for in-memory / host test filesystems; the OS
    /// adapter maps it to `fsync(2)`.
    fn sync(&mut self, _path: &str) -> Result<(), FsError> {
        Ok(())
    }
    /// Free bytes below `path`, when the filesystem can report them.
    fn available_bytes(&mut self, _path: &str) -> Option<u64> {
        None
    }
}

/// Errors reported by [`install`], [`remove`], [`list`] and [`info`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not an RKPK container.
    BadPackage(PkgError),
    /// The container has no `/MANIFEST`.
    MissingManifest,
    /// The manifest text is invalid.
    BadManifest(ManifestError),
    /// A payload hash does not match the manifest.
    Checksum,
    /// An entry path is absolute/traversing or otherwise unsafe.
    UnsafePath(String),
    /// Two entries use the same path.
    DuplicateEntry(String),
    /// One payload file exceeds [`MAX_FILE_SIZE`].
    FileTooLarge(String, u64),
    /// The package file exceeds [`MAX_PACKAGE_SIZE`].
    PackageTooLarge(u64),
    /// Not enough free space / quota.
    NoSpace { needed: u64, free: u64 },
    /// A package with this name (or its directory) already exists.
    AlreadyInstalled(String),
    /// No package with this name is installed.
    NotFound(String),
    /// The manifest declares a file the package does not contain.
    MissingEntry(String),
    /// The registry file is malformed.
    RegistryCorrupt(String),
    /// Filesystem failure.
    Io(FsError),
    /// The package name is not a valid install name.
    InvalidName(String),
}

impl Error {
    /// German, ASCII-only message used by the terminal (and host tool).
    pub fn message(&self) -> String {
        match self {
            Error::BadPackage(PkgError::BadMagic) => String::from("kein RKPK-Paket (Magic RKP1 fehlt)"),
            Error::BadPackage(PkgError::UnsupportedVersion) => {
                String::from("RKPK-Version nicht unterstuetzt")
            }
            Error::BadPackage(PkgError::BadChecksum) => String::from("Pruefsumme (CRC32) falsch"),
            Error::BadPackage(PkgError::InvalidPath) => {
                String::from("unsicherer Pfad im Paket (.. oder nicht kanonisch)")
            }
            Error::BadPackage(PkgError::InvalidEntry) => {
                String::from("doppelter oder ungueltiger Eintrag im Paket")
            }
            Error::BadPackage(PkgError::TooLarge) => String::from("Paket zu gross"),
            Error::BadPackage(_) => String::from("Paket beschaedigt"),
            Error::MissingManifest => String::from("MANIFEST fehlt im Paket"),
            Error::BadManifest(error) => format!("Manifest ungueltig: {}", error.as_str()),
            Error::Checksum => String::from("Pruefsumme falsch"),
            Error::UnsafePath(path) => format!("unsicherer Pfad im Paket: {path}"),
            Error::DuplicateEntry(path) => format!("doppelter Eintrag im Paket: {path}"),
            Error::FileTooLarge(path, size) => {
                format!("Datei zu gross: {path} ({size} Bytes, max {MAX_FILE_SIZE})")
            }
            Error::PackageTooLarge(size) => {
                format!("Paket zu gross: {size} Bytes (max {MAX_PACKAGE_SIZE})")
            }
            Error::NoSpace { needed, free } => {
                format!("kein Platz (benoetigt {needed} Bytes, frei {free} Bytes)")
            }
            Error::AlreadyInstalled(name) => format!("{name}: schon installiert"),
            Error::NotFound(name) => format!("{name}: nicht gefunden"),
            Error::MissingEntry(path) => format!("Eintrag fehlt im Paket: {path}"),
            Error::RegistryCorrupt(reason) => format!("Registry beschaedigt ({reason})"),
            Error::Io(error) => format!("Dateisystemfehler ({error:?})"),
            Error::InvalidName(name) => format!("ungueltiger Paketname: {name}"),
        }
    }
}

impl From<FsError> for Error {
    fn from(value: FsError) -> Self {
        Error::Io(value)
    }
}

/// One registry row (`/disk/pkg/db.tsv`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageRecord {
    pub name: String,
    pub version: String,
    /// Entry point relative to `/disk/apps/<name>`.
    pub entry: String,
    /// Installation time, seconds since the Unix epoch (0 = unknown).
    pub installed_at: u64,
}

impl PackageRecord {
    /// Absolute path of the installed entry point.
    pub fn entry_path(&self) -> String {
        format!("{APPS_ROOT}/{}/{}", self.name, self.entry)
    }

    /// Absolute path of the installed package directory.
    pub fn root(&self) -> String {
        format!("{APPS_ROOT}/{}", self.name)
    }
}

/// Result of a successful [`install`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub record: PackageRecord,
    pub files: usize,
    pub bytes: u64,
}

/// Detailed [`info`] result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageInfo {
    pub record: PackageRecord,
    pub desc: String,
    pub icon: Option<String>,
    pub files: usize,
    pub bytes: u64,
    pub sha256: String,
}

/// Install an application package from its raw `.rkpk` bytes.
pub fn install(fs: &mut dyn PackageFs, bytes: &[u8], now: u64) -> Result<Installed, Error> {
    if bytes.len() > MAX_PACKAGE_SIZE {
        return Err(Error::PackageTooLarge(bytes.len() as u64));
    }
    let pkg = Pkg::open(bytes).map_err(map_open_error)?;
    if pkg
        .entry(MANIFEST_PATH)
        .map(|entry| entry.kind != EntryKind::File)
        .unwrap_or(true)
    {
        return Err(Error::MissingManifest);
    }
    let manifest_bytes = pkg
        .lookup(MANIFEST_PATH)
        .ok_or(Error::MissingManifest)?;
    let manifest = Manifest::parse(manifest_bytes).map_err(Error::BadManifest)?;

    // Every entry must be canonical and inside the package namespace.
    let mut total: u64 = 0;
    for entry in pkg.entries() {
        if !is_canonical_package_path(&entry.name) {
            return Err(Error::UnsafePath(entry.name.clone()));
        }
        if entry.kind != EntryKind::File {
            continue;
        }
        if entry.data_size as usize > MAX_FILE_SIZE {
            return Err(Error::FileTooLarge(
                entry.name.clone(),
                u64::from(entry.data_size),
            ));
        }
        total = total.saturating_add(u64::from(entry.data_size));
    }
    if total > MAX_PACKAGE_SIZE as u64 {
        return Err(Error::PackageTooLarge(total));
    }

    // Integrity: SHA-256 over all payloads except /MANIFEST.
    let digest: [u8; DIGEST_SIZE] = manifest::package_digest(&pkg);
    if !manifest.verify(&digest) {
        return Err(Error::Checksum);
    }

    // Declared entry/icon must exist as package files.
    for declared in core::iter::once(&manifest.entry).chain(manifest.icon.iter()) {
        let path = manifest::package_path(declared);
        let present = pkg
            .entry(&path)
            .map(|entry| entry.kind == EntryKind::File)
            .unwrap_or(false);
        if !present {
            return Err(Error::MissingEntry(path));
        }
    }

    // Already installed?
    let records = read_registry(fs)?;
    if records.iter().any(|record| record.name == manifest.name) {
        return Err(Error::AlreadyInstalled(manifest.name));
    }
    let target = format!("{APPS_ROOT}/{}", manifest.name);
    if fs.exists(&target) {
        return Err(Error::AlreadyInstalled(manifest.name));
    }

    // Free space / quota.
    let needed = total
        .saturating_add(manifest_bytes.len() as u64)
        .saturating_add(SPACE_MARGIN);
    let free = match fs.available_bytes(APPS_ROOT) {
        Some(free) => free,
        None => DEFAULT_QUOTA.saturating_sub(used_bytes(fs, APPS_ROOT)),
    };
    if needed > free {
        return Err(Error::NoSpace { needed, free });
    }

    // Create /disk/apps and /disk/pkg if the data disk is empty.
    ensure_dir(fs, "/disk")?;
    ensure_dir(fs, APPS_ROOT)?;
    ensure_dir(fs, REGISTRY_DIR)?;

    let staging = format!("{APPS_ROOT}/{STAGING_PREFIX}{}", manifest.name);
    let _ = remove_tree(fs, &staging);
    let result = install_staged(fs, &pkg, &manifest, &staging, &target);
    let (files, installed_bytes) = match result {
        Ok(values) => values,
        Err(error) => {
            let _ = remove_tree(fs, &staging);
            return Err(error);
        }
    };
    if let Err(error) = fs.rename(&staging, &target) {
        let _ = remove_tree(fs, &staging);
        return Err(error.into());
    }
    let _ = fs.sync(&target);
    if let Some(parent) = parent_path(&target) {
        let _ = fs.sync(parent);
    }

    // Registry last: the package tree is complete and synced at this point.
    let record = PackageRecord {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        entry: manifest.entry.clone(),
        installed_at: now,
    };
    let mut updated = records;
    updated.push(record.clone());
    if let Err(error) = write_registry(fs, &updated) {
        let _ = remove_tree(fs, &target);
        return Err(error);
    }
    Ok(Installed {
        record,
        files,
        bytes: installed_bytes,
    })
}

fn install_staged(
    fs: &mut dyn PackageFs,
    pkg: &Pkg<'_>,
    manifest: &Manifest,
    staging: &str,
    target: &str,
) -> Result<(usize, u64), Error> {
    let _ = target;
    fs.mkdir(staging)?;
    ensure_dir(fs, "/disk")?;
    ensure_dir(fs, APPS_ROOT)?;
    let mut files = 0usize;
    let mut bytes = 0u64;

    // Directories first (sorted: parents before children).
    for entry in pkg.entries() {
        if entry.kind != EntryKind::Directory || entry.name == "/" {
            continue;
        }
        let Some(relative) = entry.name.strip_prefix('/') else {
            return Err(Error::UnsafePath(entry.name.clone()));
        };
        let dir = format!("{staging}/{relative}");
        ensure_dir(fs, &dir)?;
    }
    for entry in pkg.entries() {
        if entry.kind != EntryKind::File {
            continue;
        }
        let Some(relative) = entry.name.strip_prefix('/') else {
            return Err(Error::UnsafePath(entry.name.clone()));
        };
        let path = format!("{staging}/{relative}");
        if let Some(parent) = parent_path(&path) {
            ensure_dir(fs, parent)?;
        }
        let Some(data) = pkg.lookup(&entry.name) else {
            return Err(Error::MissingEntry(entry.name.clone()));
        };
        fs.write(&path, data)?;
        let _ = fs.sync(&path);
        files += 1;
        bytes = bytes.saturating_add(data.len() as u64);
    }
    // Sanity: the manifest must have been written as part of the tree.
    if !fs.exists(&format!("{staging}/MANIFEST")) {
        fs.write(&format!("{staging}/MANIFEST"), &manifest::encode(manifest))?;
        let _ = fs.sync(&format!("{staging}/MANIFEST"));
        files += 1;
    }
    Ok((files, bytes))
}

/// Remove an installed package (files and registry line).
pub fn remove(fs: &mut dyn PackageFs, name: &str) -> Result<PackageRecord, Error> {
    if !manifest::valid_name(name) {
        return Err(Error::InvalidName(String::from(name)));
    }
    let mut records = read_registry(fs)?;
    let Some(index) = records.iter().position(|record| record.name == name) else {
        return Err(Error::NotFound(String::from(name)));
    };
    let record = records.remove(index);
    let root = format!("{APPS_ROOT}/{name}");
    remove_tree(fs, &root)?;
    write_registry(fs, &records)?;
    Ok(record)
}

/// All installed packages, sorted by name (empty when there is no registry).
pub fn list(fs: &mut dyn PackageFs) -> Result<Vec<PackageRecord>, Error> {
    let mut records = read_registry(fs)?;
    records.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(records)
}

/// Registry entry plus installed-file metadata.
pub fn info(fs: &mut dyn PackageFs, name: &str) -> Result<PackageInfo, Error> {
    if !manifest::valid_name(name) {
        return Err(Error::InvalidName(String::from(name)));
    }
    let records = read_registry(fs)?;
    let record = records
        .into_iter()
        .find(|record| record.name == name)
        .ok_or_else(|| Error::NotFound(String::from(name)))?;
    let root = format!("{APPS_ROOT}/{name}");
    let (files, bytes) = count_tree(fs, &root);
    let mut desc = String::new();
    let mut icon = None;
    let mut sha256 = String::new();
    let manifest_path = format!("{root}/MANIFEST");
    if let Ok(bytes) = fs.read(&manifest_path) {
        if let Ok(manifest) = Manifest::parse(&bytes) {
            desc = manifest.desc;
            icon = manifest.icon;
            sha256 = manifest.sha256;
        }
    }
    Ok(PackageInfo {
        record,
        desc,
        icon,
        files,
        bytes,
        sha256,
    })
}

/// Read and parse the registry; a missing file means "no packages yet".
pub fn read_registry(fs: &mut dyn PackageFs) -> Result<Vec<PackageRecord>, Error> {
    if !fs.exists(REGISTRY_PATH) {
        return Ok(Vec::new());
    }
    let bytes = fs.read(REGISTRY_PATH)?;
    parse_registry(&bytes)
}

/// Parse registry bytes.
pub fn parse_registry(bytes: &[u8]) -> Result<Vec<PackageRecord>, Error> {
    if !bytes.is_ascii() {
        return Err(Error::RegistryCorrupt(String::from("nicht ASCII")));
    }
    let text = core::str::from_utf8(bytes)
        .map_err(|_| Error::RegistryCorrupt(String::from("nicht UTF-8")))?;
    let mut records: Vec<PackageRecord> = Vec::new();
    for (line_number, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 4 {
            return Err(Error::RegistryCorrupt(format!(
                "Zeile {} hat {} Felder statt 4",
                line_number + 1,
                fields.len()
            )));
        }
        if !manifest::valid_name(fields[0]) {
            return Err(Error::RegistryCorrupt(format!(
                "Zeile {}: ungueltiger Name",
                line_number + 1
            )));
        }
        if !manifest::valid_version(fields[1]) {
            return Err(Error::RegistryCorrupt(format!(
                "Zeile {}: ungueltige Version",
                line_number + 1
            )));
        }
        if !manifest::valid_relative_path(fields[2]) {
            return Err(Error::RegistryCorrupt(format!(
                "Zeile {}: ungueltiger Eintrag",
                line_number + 1
            )));
        }
        let installed_at = fields[3].parse::<u64>().map_err(|_| {
            Error::RegistryCorrupt(format!("Zeile {}: ungueltiges Datum", line_number + 1))
        })?;
        if records.iter().any(|record| record.name == fields[0]) {
            return Err(Error::RegistryCorrupt(format!(
                "Zeile {}: doppelter Name",
                line_number + 1
            )));
        }
        records.push(PackageRecord {
            name: String::from(fields[0]),
            version: String::from(fields[1]),
            entry: String::from(fields[2]),
            installed_at,
        });
    }
    Ok(records)
}

/// Serialise the registry (sorted by name, comment header, trailing newline).
pub fn format_registry(records: &[PackageRecord]) -> Vec<u8> {
    let mut sorted: Vec<&PackageRecord> = records.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut text = String::from("# rkos-pkg registry v1\n");
    text.push_str("# name\tversion\tentry\tinstalled_at (unix seconds)\n");
    for record in sorted {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            record.name, record.version, record.entry, record.installed_at
        ));
    }
    text.into_bytes()
}

/// Atomically replace the registry (`tmp` + `fsync` + `rename` + dir sync).
pub fn write_registry(fs: &mut dyn PackageFs, records: &[PackageRecord]) -> Result<(), Error> {
    ensure_dir(fs, REGISTRY_DIR)?;
    let data = format_registry(records);
    write_atomic(fs, REGISTRY_PATH, REGISTRY_TMP, &data)
}

fn write_atomic(
    fs: &mut dyn PackageFs,
    path: &str,
    tmp: &str,
    data: &[u8],
) -> Result<(), Error> {
    fs.write(tmp, data)?;
    fs.sync(tmp)?;
    let mut renamed = fs.rename(tmp, path);
    // POSIX/FAT `rename` replaces an existing file. The RAMFS used by host
    // tests refuses with `Exists`, so fall back to remove + rename there.
    if renamed == Err(FsError::Exists) {
        let _ = fs.remove_file(path);
        renamed = fs.rename(tmp, path);
    }
    if let Err(error) = renamed {
        let _ = fs.remove_file(tmp);
        return Err(error.into());
    }
    let _ = fs.sync(path);
    if let Some(parent) = parent_path(path) {
        let _ = fs.sync(parent);
    }
    Ok(())
}

/// Build an application package (`RKPK` + `/MANIFEST`) from files.
///
/// `files` are package paths (`/bin/app`); the manifest gets `sha256` over all
/// payloads except `/MANIFEST`, matching [`install`]'s verification.
pub fn build_package(
    files: &[crate::BuildEntry<'_>],
    spec: &Manifest,
) -> Result<Vec<u8>, Error> {
    let mut seen = alloc::collections::BTreeMap::new();
    let mut total = 0u64;
    for entry in files {
        let path = entry.path;
        if !is_canonical_package_path(path) {
            return Err(Error::UnsafePath(String::from(path)));
        }
        if path == MANIFEST_PATH {
            return Err(Error::UnsafePath(String::from(path)));
        }
        if seen.insert(String::from(path), ()).is_some() {
            return Err(Error::DuplicateEntry(String::from(path)));
        }
        if entry.kind == EntryKind::File {
            if entry.data.len() > MAX_FILE_SIZE {
                return Err(Error::FileTooLarge(
                    String::from(path),
                    entry.data.len() as u64,
                ));
            }
            total = total.saturating_add(entry.data.len() as u64);
        }
    }
    if total > MAX_PACKAGE_SIZE as u64 {
        return Err(Error::PackageTooLarge(total));
    }
    if !manifest::valid_name(&spec.name) {
        return Err(Error::InvalidName(spec.name.clone()));
    }
    if !manifest::valid_version(&spec.version) {
        return Err(Error::BadManifest(ManifestError::InvalidValue("version")));
    }
    if !manifest::valid_desc(&spec.desc) {
        return Err(Error::BadManifest(ManifestError::InvalidValue("desc")));
    }
    if !manifest::valid_relative_path(&spec.entry) {
        return Err(Error::BadManifest(ManifestError::InvalidValue("entry")));
    }
    if let Some(icon) = &spec.icon {
        if !manifest::valid_relative_path(icon) {
            return Err(Error::BadManifest(ManifestError::InvalidValue("icon")));
        }
    }
    // Declared entry/icon must be part of the package.
    for declared in core::iter::once(&spec.entry).chain(spec.icon.iter()) {
        let path = manifest::package_path(declared);
        if !seen.contains_key(&path) {
            return Err(Error::MissingEntry(path));
        }
    }

    // Hash in build order: the payloads sorted by path, without /MANIFEST.
    let digest = manifest::payload_digest(
        files
            .iter()
            .filter(|entry| entry.kind == EntryKind::File && entry.path != MANIFEST_PATH)
            .map(|entry| (entry.path, entry.data)),
    );
    let mut manifest = spec.clone();
    manifest.sha256 = hex(&digest);
    let manifest_bytes = manifest::encode(&manifest);

    let mut all: Vec<crate::BuildEntry<'_>> = files.to_vec();
    all.push(crate::BuildEntry::file(MANIFEST_PATH, &manifest_bytes));
    crate::build(&all).map_err(Error::BadPackage)
}

/// `true` for `/a/b` style paths without `.`, `..`, `//` or trailing `/`.
pub fn is_canonical_package_path(path: &str) -> bool {
    crate::is_canonical_path(path)
}

fn map_open_error(error: PkgError) -> Error {
    match error {
        PkgError::InvalidPath => Error::UnsafePath(String::from("/")),
        other => Error::BadPackage(other),
    }
}

fn parent_path(path: &str) -> Option<&str> {
    if path == "/" || path.is_empty() {
        return None;
    }
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => Some("/"),
        Some(index) => Some(&trimmed[..index]),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn ensure_dir(fs: &mut dyn PackageFs, path: &str) -> Result<(), Error> {
    if fs.is_dir(path) {
        return Ok(());
    }
    if fs.exists(path) {
        return Err(FsError::NotADirectory.into());
    }
    if let Some(parent) = parent_path(path) {
        if parent != "/" {
            ensure_dir(fs, parent)?;
        }
    }
    match fs.mkdir(path) {
        Ok(()) => Ok(()),
        Err(FsError::Exists) if fs.is_dir(path) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Remove `path` recursively; a missing path is not an error.
pub fn remove_tree(fs: &mut dyn PackageFs, path: &str) -> Result<(), Error> {
    if !fs.exists(path) {
        return Ok(());
    }
    remove_tree_inner(fs, path, 0)
}

fn remove_tree_inner(fs: &mut dyn PackageFs, path: &str, depth: usize) -> Result<(), Error> {
    if depth > MAX_DEPTH {
        return Err(FsError::Io.into());
    }
    if fs.is_dir(path) {
        let names = fs.list(path)?;
        for name in names {
            remove_tree_inner(fs, &join(path, &name), depth + 1)?;
        }
        fs.remove_dir(path)?;
    } else {
        fs.remove_file(path)?;
    }
    Ok(())
}

fn used_bytes(fs: &mut dyn PackageFs, path: &str) -> u64 {
    used_bytes_inner(fs, path, 0)
}

fn used_bytes_inner(fs: &mut dyn PackageFs, path: &str, depth: usize) -> u64 {
    if depth > MAX_DEPTH {
        return 0;
    }
    if !fs.is_dir(path) {
        return fs.file_size(path).unwrap_or(0);
    }
    let Ok(names) = fs.list(path) else {
        return 0;
    };
    let mut total = 0u64;
    for name in names {
        total = total.saturating_add(used_bytes_inner(fs, &join(path, &name), depth + 1));
    }
    total
}

fn count_tree(fs: &mut dyn PackageFs, path: &str) -> (usize, u64) {
    count_tree_inner(fs, path, 0)
}

fn count_tree_inner(fs: &mut dyn PackageFs, path: &str, depth: usize) -> (usize, u64) {
    if depth > MAX_DEPTH || !fs.exists(path) {
        return (0, 0);
    }
    if !fs.is_dir(path) {
        return (1, fs.file_size(path).unwrap_or(0));
    }
    let Ok(names) = fs.list(path) else {
        return (0, 0);
    };
    let mut files = 0usize;
    let mut bytes = 0u64;
    for name in names {
        let (child_files, child_bytes) = count_tree_inner(fs, &join(path, &name), depth + 1);
        files += child_files;
        bytes = bytes.saturating_add(child_bytes);
    }
    (files, bytes)
}
