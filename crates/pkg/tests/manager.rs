//! Host tests for the local package manager (`rkpkg`), using an in-memory
//! filesystem instead of the kernel VFS.
//!
//! Covered: install -> list -> info -> remove roundtrip, checksum mismatch,
//! path traversal (`..`), duplicate entries, duplicate installs, out-of-space
//! rollback and the registry text roundtrip.

use std::collections::BTreeMap;

use rkos_pkg::manifest::{self, Manifest};
use rkos_pkg::manager::{
    self, Error, PackageFs, FsError, DEFAULT_QUOTA, REGISTRY_PATH, REGISTRY_TMP,
};
use rkos_pkg::{sha256, BuildEntry, Pkg, HEADER_SIZE};

// ---------------------------------------------------------------------------
// Mock filesystem
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Node {
    Dir,
    File(Vec<u8>),
}

struct MockFs {
    nodes: BTreeMap<String, Node>,
    capacity: Option<u64>,
    fail_writes: bool,
}

impl MockFs {
    fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(String::from("/"), Node::Dir);
        nodes.insert(String::from("/disk"), Node::Dir);
        Self {
            nodes,
            capacity: None,
            fail_writes: false,
        }
    }

    fn with_capacity(bytes: u64) -> Self {
        let mut fs = Self::new();
        fs.capacity = Some(bytes);
        fs
    }

    fn used(&self) -> u64 {
        self.nodes
            .values()
            .map(|node| match node {
                Node::Dir => 0,
                Node::File(data) => data.len() as u64,
            })
            .sum()
    }

    fn kind(&self, path: &str) -> Option<&Node> {
        self.nodes.get(path)
    }

    fn children(&self, dir: &str) -> Vec<String> {
        let prefix = if dir == "/" {
            String::from("/")
        } else {
            format!("{dir}/")
        };
        let mut names = Vec::new();
        for path in self.nodes.keys() {
            if let Some(rest) = path.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    names.push(String::from(rest));
                }
            }
        }
        names
    }

    fn parent_ok(&self, path: &str) -> bool {
        let parent = match path.rfind('/') {
            Some(0) => "/",
            Some(index) => &path[..index],
            None => return false,
        };
        matches!(self.kind(parent), Some(Node::Dir))
    }
}

impl PackageFs for MockFs {
    fn exists(&mut self, path: &str) -> bool {
        self.nodes.contains_key(path)
    }

    fn is_dir(&mut self, path: &str) -> bool {
        matches!(self.kind(path), Some(Node::Dir))
    }

    fn file_size(&mut self, path: &str) -> Option<u64> {
        match self.kind(path) {
            Some(Node::File(data)) => Some(data.len() as u64),
            _ => None,
        }
    }

    fn read(&mut self, path: &str) -> Result<Vec<u8>, FsError> {
        match self.kind(path) {
            Some(Node::File(data)) => Ok(data.clone()),
            Some(Node::Dir) => Err(FsError::IsDirectory),
            None => Err(FsError::NotFound),
        }
    }

    fn write(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        if self.fail_writes {
            return Err(FsError::Io);
        }
        if matches!(self.kind(path), Some(Node::Dir)) {
            return Err(FsError::IsDirectory);
        }
        if !self.parent_ok(path) {
            return Err(FsError::NotFound);
        }
        if let Some(capacity) = self.capacity {
            let previous = match self.kind(path) {
                Some(Node::File(existing)) => existing.len() as u64,
                _ => 0,
            };
            let projected = self.used() - previous + data.len() as u64;
            if projected > capacity {
                return Err(FsError::NoSpace);
            }
        }
        self.nodes
            .insert(String::from(path), Node::File(data.to_vec()));
        Ok(())
    }

    fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        if self.nodes.contains_key(path) {
            return Err(FsError::Exists);
        }
        if !self.parent_ok(path) {
            return Err(FsError::NotFound);
        }
        self.nodes.insert(String::from(path), Node::Dir);
        Ok(())
    }

    fn remove_file(&mut self, path: &str) -> Result<(), FsError> {
        match self.kind(path) {
            Some(Node::File(_)) => {
                self.nodes.remove(path);
                Ok(())
            }
            Some(Node::Dir) => Err(FsError::IsDirectory),
            None => Err(FsError::NotFound),
        }
    }

    fn remove_dir(&mut self, path: &str) -> Result<(), FsError> {
        match self.kind(path) {
            Some(Node::Dir) => {
                if !self.children(path).is_empty() {
                    return Err(FsError::Io);
                }
                self.nodes.remove(path);
                Ok(())
            }
            Some(Node::File(_)) => Err(FsError::NotADirectory),
            None => Err(FsError::NotFound),
        }
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        if !self.nodes.contains_key(from) {
            return Err(FsError::NotFound);
        }
        if !self.parent_ok(to) {
            return Err(FsError::NotFound);
        }
        let mut moved: Vec<(String, Node)> = Vec::new();
        for (path, node) in &self.nodes {
            if path == from || path.starts_with(&format!("{from}/")) {
                let suffix = &path[from.len()..];
                moved.push((format!("{to}{suffix}"), node.clone()));
            }
        }
        self.nodes.retain(|path, _| {
            !(path == from || path.starts_with(&format!("{from}/")))
        });
        for (path, node) in moved {
            self.nodes.insert(path, node);
        }
        Ok(())
    }

    fn list(&mut self, dir: &str) -> Result<Vec<String>, FsError> {
        if !self.is_dir(dir) {
            return Err(FsError::NotADirectory);
        }
        Ok(self.children(dir))
    }

    fn available_bytes(&mut self, _path: &str) -> Option<u64> {
        self.capacity.map(|capacity| capacity.saturating_sub(self.used()))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn spec(entry: &str) -> Manifest {
    Manifest {
        name: String::from("demo"),
        version: String::from("1.0"),
        desc: String::from("Kleine Demo-App"),
        entry: String::from(entry),
        icon: None,
        sha256: String::new(),
    }
}

fn demo_package() -> Vec<u8> {
    let files = [
        BuildEntry::executable("/bin/demo.elf", b"\x7fELF-demo-payload"),
        BuildEntry::file("/README", b"demo readme\n"),
    ];
    manager::build_package(&files, &spec("bin/demo.elf")).expect("build package")
}

/// Overwrite the first entry name with `new_name` and repair the header CRC.
fn patch_entry_name(image: &mut [u8], old: &[u8], new: &[u8]) {
    assert!(new.len() < rkos_pkg::NAME_SIZE);
    let at = image
        .windows(old.len())
        .position(|window| window == old)
        .expect("entry name in package");
    image[at..at + new.len()].copy_from_slice(new);
    for byte in &mut image[at + new.len()..at + rkos_pkg::NAME_SIZE] {
        *byte = 0;
    }
    let crc = rkos_pkg::crc32(&image[HEADER_SIZE..]);
    image[20..24].copy_from_slice(&crc.to_le_bytes());
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn install_list_info_remove_roundtrip() {
    let mut fs = MockFs::new();
    let installed = manager::install(&mut fs, &demo_package(), 1_700_000_000).unwrap();
    assert_eq!(installed.record.name, "demo");
    assert_eq!(installed.record.version, "1.0");
    assert_eq!(installed.record.entry, "bin/demo.elf");
    assert_eq!(installed.record.installed_at, 1_700_000_000);

    // Files are extracted under /disk/apps/<name>/.
    let entry = "/disk/apps/demo/bin/demo.elf";
    assert_eq!(fs.read(entry).unwrap(), b"\x7fELF-demo-payload");
    assert_eq!(
        fs.read("/disk/apps/demo/README").unwrap(),
        b"demo readme\n"
    );
    assert!(fs.exists("/disk/apps/demo/MANIFEST"));
    // No staging leftovers and no temp registry.
    assert!(!fs.exists("/disk/apps/.rkpkg-demo"));
    assert!(!fs.exists(REGISTRY_TMP));

    // Registry line format.
    let registry = String::from_utf8(fs.read(REGISTRY_PATH).unwrap()).unwrap();
    assert!(
        registry.contains("demo\t1.0\tbin/demo.elf\t1700000000\n"),
        "registry: {registry:?}"
    );

    let list = manager::list(&mut fs).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "demo");

    let info = manager::info(&mut fs, "demo").unwrap();
    assert_eq!(info.desc, "Kleine Demo-App");
    assert_eq!(info.record.entry_path(), "/disk/apps/demo/bin/demo.elf");
    assert_eq!(info.files, 3); // demo.elf, README, MANIFEST
    assert!(!info.sha256.is_empty());
    assert_eq!(info.icon, None);

    let removed = manager::remove(&mut fs, "demo").unwrap();
    assert_eq!(removed.name, "demo");
    assert!(!fs.exists("/disk/apps/demo"));
    assert!(manager::list(&mut fs).unwrap().is_empty());
    let registry = String::from_utf8(fs.read(REGISTRY_PATH).unwrap()).unwrap();
    assert!(!registry.contains("demo\t"));
}

#[test]
fn wrong_checksum_aborts_without_files() {
    let mut fs = MockFs::new();
    let manifest = Manifest {
        name: String::from("demo"),
        version: String::from("1.0"),
        desc: String::new(),
        entry: String::from("bin/demo.elf"),
        icon: None,
        sha256: "00".repeat(32),
    };
    let manifest_bytes = manifest::encode(&manifest);
    let image = Pkg::build(&[
        BuildEntry::file("/bin/demo.elf", b"\x7fELF-tampered"),
        BuildEntry::file("/MANIFEST", &manifest_bytes),
    ])
    .unwrap();
    let error = manager::install(&mut fs, &image, 0).unwrap_err();
    assert_eq!(error, Error::Checksum);
    assert_eq!(error.message(), "Pruefsumme falsch");
    assert!(!fs.exists("/disk/apps/demo"));
    assert!(!fs.exists("/disk/apps/.rkpkg-demo"));
    assert!(!fs.exists(REGISTRY_PATH));
}

#[test]
fn traversal_path_is_rejected() {
    let mut fs = MockFs::new();
    let mut image = demo_package();
    patch_entry_name(&mut image, b"/bin/demo.elf", b"/../demo.elf");
    let error = manager::install(&mut fs, &image, 0).unwrap_err();
    assert!(matches!(error, Error::UnsafePath(_)), "got {error:?}");
    assert!(!fs.exists("/disk/apps/demo"));
    assert!(!fs.exists("/disk/apps/.rkpkg-demo"));
    assert!(!fs.exists(REGISTRY_PATH));
    // Even the raw parser rejects it.
    assert!(Pkg::open(&image).is_err());
}

#[test]
fn duplicate_entry_is_rejected() {
    let mut fs = MockFs::new();
    let mut image = demo_package();
    patch_entry_name(&mut image, b"/README", b"/MANIFEST");
    let error = manager::install(&mut fs, &image, 0).unwrap_err();
    assert!(
        matches!(error, Error::BadPackage(rkos_pkg::PkgError::InvalidEntry)),
        "got {error:?}"
    );
    assert!(!fs.exists("/disk/apps/demo"));
    assert!(!fs.exists(REGISTRY_PATH));
}

#[test]
fn duplicate_install_reports_already_installed() {
    let mut fs = MockFs::new();
    manager::install(&mut fs, &demo_package(), 1).unwrap();
    let error = manager::install(&mut fs, &demo_package(), 2).unwrap_err();
    assert_eq!(error, Error::AlreadyInstalled(String::from("demo")));
    assert!(error.message().contains("schon installiert"));
    // The existing installation and registry are untouched.
    assert_eq!(manager::list(&mut fs).unwrap().len(), 1);
    assert_eq!(
        manager::info(&mut fs, "demo").unwrap().record.installed_at,
        1
    );
}

#[test]
fn no_space_aborts_without_files() {
    let mut fs = MockFs::with_capacity(64);
    let error = manager::install(&mut fs, &demo_package(), 0).unwrap_err();
    match error {
        Error::NoSpace { needed, free } => {
            assert!(needed > free, "needed {needed} free {free}");
        }
        other => panic!("expected NoSpace, got {other:?}"),
    }
    assert!(!fs.exists("/disk/apps/demo"));
    assert!(!fs.exists("/disk/apps/.rkpkg-demo"));
    assert!(!fs.exists(REGISTRY_PATH));
}

#[test]
fn failed_write_rolls_back_the_staging_tree() {
    let mut fs = MockFs::new();
    fs.fail_writes = true;
    let error = manager::install(&mut fs, &demo_package(), 0).unwrap_err();
    assert!(matches!(error, Error::Io(FsError::Io)), "got {error:?}");
    assert!(!fs.exists("/disk/apps/demo"));
    assert!(!fs.exists("/disk/apps/.rkpkg-demo"));
}

#[test]
fn remove_unknown_package_is_not_found() {
    let mut fs = MockFs::new();
    let error = manager::remove(&mut fs, "ghost").unwrap_err();
    assert_eq!(error, Error::NotFound(String::from("ghost")));
    assert!(error.message().contains("nicht gefunden"));
}

#[test]
fn registry_roundtrip_and_corruption() {
    let records = vec![
        manager::PackageRecord {
            name: String::from("alpha"),
            version: String::from("1.2.3"),
            entry: String::from("alpha.elf"),
            installed_at: 42,
        },
        manager::PackageRecord {
            name: String::from("beta"),
            version: String::from("2.0"),
            entry: String::from("bin/beta"),
            installed_at: 0,
        },
    ];
    let text = manager::format_registry(&records);
    let parsed = manager::parse_registry(&text).unwrap();
    assert_eq!(parsed, records);

    assert!(manager::parse_registry(b"broken\n").is_err());
    assert!(manager::parse_registry(b"a\t1\tb\tnotanumber\n").is_err());
    assert!(manager::parse_registry(b"a\t1\t../escape\t0\n").is_err());
    assert!(manager::parse_registry(b"a\t1\tb\t0\na\t2\tc\t0\n").is_err());
}

#[test]
fn registry_survives_missing_file_as_empty_list() {
    let mut fs = MockFs::new();
    assert!(manager::list(&mut fs).unwrap().is_empty());
    assert_eq!(DEFAULT_QUOTA >= 32 * 1024 * 1024, true);
}

#[test]
fn build_package_manifest_is_valid_and_verifiable() {
    let image = demo_package();
    let pkg = Pkg::open(&image).unwrap();
    let manifest = Manifest::parse(pkg.lookup(rkos_pkg::MANIFEST_PATH).unwrap()).unwrap();
    assert_eq!(manifest.name, "demo");
    assert_eq!(manifest.entry, "bin/demo.elf");
    let digest = manifest::package_digest(&pkg);
    assert!(manifest.verify(&digest));
    assert_eq!(manifest.sha256, hex(&digest));
}

fn hex(digest: &[u8; 32]) -> String {
    rkos_pkg::sha256::hex(digest)
}

#[test]
fn sha256_of_empty_payload() {
    // Sanity: manifest hashes the payload, not the manifest itself.
    let empty: Vec<(&str, &[u8])> = Vec::new();
    assert_eq!(manifest::payload_digest(empty), sha256::sha256(b""));
}
