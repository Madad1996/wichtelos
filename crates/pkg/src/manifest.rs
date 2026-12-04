//! `/MANIFEST` inside an RKPK application package.
//!
//! The system package (`system.rkos`) is a flat container whose layout is
//! defined by [`crate::Pkg`]. Application packages installed by `rkpkg` carry an
//! additional ASCII manifest so the installer knows the package name, version
//! and entry point **without** trusting the file name on disk.
//!
//! # Format
//!
//! Plain ASCII, one `key=value` pair per line, `#` starts a comment line, lines
//! end in `\n` (a trailing `\r` is accepted for host editors). Keys are fixed:
//!
//! ```text
//! # rkos package manifest (RKPK v1)
//! rkpk=1
//! name=demo
//! version=1.0
//! desc=Kleine Demo-App
//! entry=bin/demo.elf
//! icon=icon.ppm            (optional)
//! sha256=<64 hex chars>    (SHA-256 over the payload, see below)
//! ```
//!
//! * `name` is the install name: `[a-z0-9][a-z0-9._-]{0,63}`, never `.`/`..`.
//! * `entry` and `icon` are **relative** paths inside the package (no leading
//!   `/`, no `.`/`..` components). `entry` becomes
//!   `/disk/apps/<name>/<entry>` after installation.
//! * `desc` is a single line of printable ASCII (may be empty).
//! * `sha256` is the SHA-256 over the concatenation of the payloads of all
//!   regular files in the package **except** `/MANIFEST`, in the entry-table
//!   order (the parser sorts entries by path). The CRC32 in the RKPK header
//!   protects the container; the manifest hash additionally pins the payload
//!   and travels with an extracted package.
//!
//! Duplicate keys, unknown keys, missing required keys and invalid values are
//! rejected by [`Manifest::parse`].

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::sha256::{from_hex, hex, sha256, DIGEST_SIZE, Sha256};

/// Path of the manifest inside a package.
pub const MANIFEST_PATH: &str = "/MANIFEST";
/// Manifest format version written by [`encode`].
pub const MANIFEST_VERSION: u32 = 1;
/// Longest accepted package name.
pub const MAX_NAME: usize = 64;
/// Longest accepted version string.
pub const MAX_VERSION: usize = 32;
/// Longest accepted description.
pub const MAX_DESC: usize = 200;
/// Longest accepted entry/icon path.
pub const MAX_RELATIVE_PATH: usize = 200;

/// Manifest parse/validation error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// Input exceeded [`MAX_MANIFEST`] bytes.
    TooLarge,
    /// Non-ASCII byte or NUL.
    NotAscii,
    /// `key=value` without `=`.
    InvalidLine(usize),
    /// Same key twice.
    DuplicateKey(String),
    /// Key is not part of RKPK v1.
    UnknownKey(String),
    /// A required key is missing.
    MissingKey(&'static str),
    /// `rkpk=` is not `1`.
    UnsupportedVersion,
    /// Value violates the documented rules.
    InvalidValue(&'static str),
    /// `sha256` is not 64 hex characters.
    InvalidHash,
}

impl ManifestError {
    /// Short English reason (the terminal prints its own German text).
    pub fn as_str(&self) -> &'static str {
        match self {
            ManifestError::TooLarge => "manifest too large",
            ManifestError::NotAscii => "manifest is not ASCII",
            ManifestError::InvalidLine(_) => "invalid manifest line",
            ManifestError::DuplicateKey(_) => "duplicate manifest key",
            ManifestError::UnknownKey(_) => "unknown manifest key",
            ManifestError::MissingKey(_) => "missing manifest key",
            ManifestError::UnsupportedVersion => "unsupported manifest version",
            ManifestError::InvalidValue(_) => "invalid manifest value",
            ManifestError::InvalidHash => "invalid sha256",
        }
    }
}

impl core::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Largest accepted manifest text.
pub const MAX_MANIFEST: usize = 4096;

/// Parsed `/MANIFEST`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub desc: String,
    pub entry: String,
    pub icon: Option<String>,
    /// Hex-encoded SHA-256 of the payload (64 lower-case characters).
    pub sha256: String,
}

impl Manifest {
    /// Parse and validate manifest text.
    pub fn parse(text: &[u8]) -> Result<Self, ManifestError> {
        if text.len() > MAX_MANIFEST {
            return Err(ManifestError::TooLarge);
        }
        if !text.is_ascii() || text.contains(&0) {
            return Err(ManifestError::NotAscii);
        }
        let text = core::str::from_utf8(text).map_err(|_| ManifestError::NotAscii)?;

        let mut rkpk: Option<u32> = None;
        let mut name: Option<String> = None;
        let mut version: Option<String> = None;
        let mut desc: Option<String> = None;
        let mut entry: Option<String> = None;
        let mut icon: Option<String> = None;
        let mut sha256_value: Option<String> = None;

        for (line_number, raw_line) in text.split('\n').enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, value)) = trimmed.split_once('=') else {
                return Err(ManifestError::InvalidLine(line_number + 1));
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "rkpk" => {
                    if rkpk.is_some() {
                        return Err(ManifestError::DuplicateKey(key.to_string()));
                    }
                    let parsed: u32 = value
                        .parse()
                        .map_err(|_| ManifestError::InvalidValue("rkpk"))?;
                    if parsed != MANIFEST_VERSION {
                        return Err(ManifestError::UnsupportedVersion);
                    }
                    rkpk = Some(parsed);
                }
                "name" => {
                    if name.is_some() {
                        return Err(ManifestError::DuplicateKey(key.to_string()));
                    }
                    if !valid_name(value) {
                        return Err(ManifestError::InvalidValue("name"));
                    }
                    name = Some(value.to_string());
                }
                "version" => {
                    if version.is_some() {
                        return Err(ManifestError::DuplicateKey(key.to_string()));
                    }
                    if !valid_version(value) {
                        return Err(ManifestError::InvalidValue("version"));
                    }
                    version = Some(value.to_string());
                }
                "desc" => {
                    if desc.is_some() {
                        return Err(ManifestError::DuplicateKey(key.to_string()));
                    }
                    if !valid_desc(value) {
                        return Err(ManifestError::InvalidValue("desc"));
                    }
                    desc = Some(value.to_string());
                }
                "entry" => {
                    if entry.is_some() {
                        return Err(ManifestError::DuplicateKey(key.to_string()));
                    }
                    if !valid_relative_path(value) {
                        return Err(ManifestError::InvalidValue("entry"));
                    }
                    entry = Some(value.to_string());
                }
                "icon" => {
                    if icon.is_some() {
                        return Err(ManifestError::DuplicateKey(key.to_string()));
                    }
                    if !valid_relative_path(value) {
                        return Err(ManifestError::InvalidValue("icon"));
                    }
                    icon = Some(value.to_string());
                }
                "sha256" => {
                    if sha256_value.is_some() {
                        return Err(ManifestError::DuplicateKey(key.to_string()));
                    }
                    if from_hex(value).is_none() {
                        return Err(ManifestError::InvalidHash);
                    }
                    sha256_value = Some(value.to_ascii_lowercase());
                }
                other => return Err(ManifestError::UnknownKey(other.to_string())),
            }
        }

        if rkpk.is_none() {
            return Err(ManifestError::MissingKey("rkpk"));
        }
        Ok(Self {
            name: name.ok_or(ManifestError::MissingKey("name"))?,
            version: version.ok_or(ManifestError::MissingKey("version"))?,
            desc: desc.unwrap_or_default(),
            entry: entry.ok_or(ManifestError::MissingKey("entry"))?,
            icon,
            sha256: sha256_value.ok_or(ManifestError::MissingKey("sha256"))?,
        })
    }

    /// Verify a payload hash against the manifest.
    pub fn verify(&self, digest: &[u8; DIGEST_SIZE]) -> bool {
        self.sha256.eq_ignore_ascii_case(&hex(digest))
    }
}

/// Encode a manifest as ASCII text (with a trailing newline).
pub fn encode(manifest: &Manifest) -> Vec<u8> {
    let mut out = String::new();
    out.push_str("# rkos package manifest (RKPK v1)\n");
    out.push_str(&format!("rkpk={MANIFEST_VERSION}\n"));
    out.push_str(&format!("name={}\n", manifest.name));
    out.push_str(&format!("version={}\n", manifest.version));
    out.push_str(&format!("desc={}\n", manifest.desc));
    out.push_str(&format!("entry={}\n", manifest.entry));
    if let Some(icon) = &manifest.icon {
        out.push_str(&format!("icon={icon}\n"));
    }
    out.push_str(&format!("sha256={}\n", manifest.sha256));
    out.into_bytes()
}

/// SHA-256 over the payload of a package (all files except `/MANIFEST`).
///
/// The order is the one [`crate::Pkg::entries`] returns: sorted by path. This is
/// the exact hash written to the manifest by [`crate::build_package`] and
/// re-computed by [`crate::install`].
pub fn payload_digest<'a, I>(entries: I) -> [u8; DIGEST_SIZE]
where
    I: IntoIterator<Item = (&'a str, &'a [u8])>,
{
    // The builder lays payloads out in BTreeMap order (sorted by path), and
    // `Pkg::entries` returns the same order, so hash sorted by path here too.
    let mut list: Vec<(&str, &[u8])> = entries
        .into_iter()
        .filter(|(path, _)| *path != MANIFEST_PATH)
        .collect();
    list.sort_by(|a, b| a.0.cmp(b.0));
    let mut hasher = Sha256::new();
    for (_, data) in list {
        hasher.update(data);
    }
    hasher.finish()
}

/// Hash helper over a package's file payloads.
pub fn package_digest(pkg: &crate::Pkg<'_>) -> [u8; DIGEST_SIZE] {
    let mut hasher = Sha256::new();
    for entry in pkg.entries() {
        if entry.name == MANIFEST_PATH || entry.kind != crate::EntryKind::File {
            continue;
        }
        if let Some(data) = pkg.lookup(&entry.name) {
            hasher.update(data);
        }
    }
    hasher.finish()
}

/// `true` when `name` is a valid install name.
pub fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME || name == "." || name == ".." {
        return false;
    }
    let bytes = name.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_'))
}

/// `true` when `version` is a safe single token (`[A-Za-z0-9._+-]`).
pub fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= MAX_VERSION
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+' | b'_'))
}

/// `true` when `desc` is a single line of printable ASCII.
pub fn valid_desc(desc: &str) -> bool {
    desc.len() <= MAX_DESC && desc.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

/// `true` when `path` is a relative, traversal-free package path.
pub fn valid_relative_path(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_RELATIVE_PATH || path.starts_with('/') {
        return false;
    }
    if !path.bytes().all(|byte| (0x21..0x7f).contains(&byte) && byte != b'\\') {
        return false;
    }
    path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Resolve a manifest-relative path to a package path (`bin/x` -> `/bin/x`).
pub fn package_path(relative: &str) -> String {
    format!("/{relative}")
}

/// Verify the overall payload hash of `pkg` using `manifest`.
pub fn verify_package(pkg: &crate::Pkg<'_>, manifest: &Manifest) -> bool {
    manifest.verify(&package_digest(pkg))
}

/// Hash a byte slice (re-export for callers that only need the digest).
pub fn digest(data: &[u8]) -> [u8; DIGEST_SIZE] {
    sha256(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        Manifest {
            name: String::from("demo"),
            version: String::from("1.0"),
            desc: String::from("Demo App"),
            entry: String::from("bin/demo.elf"),
            icon: Some(String::from("icon.ppm")),
            sha256: hex(&sha256(b"payload")),
        }
    }

    #[test]
    fn roundtrip() {
        let manifest = sample();
        let parsed = Manifest::parse(&encode(&manifest)).unwrap();
        assert_eq!(parsed, manifest);
        assert!(parsed.verify(&sha256(b"payload")));
        assert!(!parsed.verify(&sha256(b"other")));
    }

    #[test]
    fn missing_and_unknown_keys_are_rejected() {
        let err = Manifest::parse(b"rkpk=1\nname=x\nversion=1\nentry=a\n").unwrap_err();
        assert_eq!(err, ManifestError::MissingKey("sha256"));
        let err = Manifest::parse(b"rkpk=1\nname=x\nversion=1\nentry=a\nsha256=00\n").unwrap_err();
        assert_eq!(err, ManifestError::InvalidHash);
        let hash = "0".repeat(64);
        let text = format!("rkpk=1\nname=x\nversion=1\nentry=a\nsha256={hash}\nbogus=1\n");
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(ManifestError::UnknownKey(_))
        ));
    }

    #[test]
    fn duplicate_keys_are_rejected() {
        let hash = "0".repeat(64);
        let text = format!(
            "rkpk=1\nname=x\nname=y\nversion=1\nentry=a\nsha256={hash}\n"
        );
        assert!(matches!(
            Manifest::parse(text.as_bytes()),
            Err(ManifestError::DuplicateKey(_))
        ));
    }

    #[test]
    fn traversal_and_unsafe_names_are_rejected() {
        for name in ["", ".", "..", "../x", "Upper", "a/b", "a b", "-x"] {
            assert!(!valid_name(name), "name accepted: {name:?}");
        }
        for path in ["../x", "/etc/passwd", "a/../b", "a//b", "./a", "a b", "a\\b"] {
            assert!(!valid_relative_path(path), "path accepted: {path:?}");
        }
        assert!(valid_name("demo-1.2_x"));
        assert!(valid_rel_ok("bin/demo.elf"));
    }

    fn valid_rel_ok(path: &str) -> bool {
        valid_relative_path(path)
    }

    #[test]
    fn comments_and_crlf_are_accepted() {
        let hash = "0".repeat(64);
        let text = format!(
            "# comment\r\nrkpk = 1\r\nname = demo\r\nversion = 1.0\r\ndesc = \r\nentry = app\r\nsha256 = {hash}\r\n"
        );
        let parsed = Manifest::parse(text.as_bytes()).unwrap();
        assert_eq!(parsed.name, "demo");
        assert!(parsed.icon.is_none());
        assert_eq!(parsed.desc, "");
    }
}
