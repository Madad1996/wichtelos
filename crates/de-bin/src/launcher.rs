//! Launcher configuration: `/etc/launcher.conf` + override `/disk/rkos/launcher.conf`.
//!
//! Format (INI-like, one entry per line):
//!
//! ```text
//! # name = pfad [icon]
//! Terminal      = /apps/terminal.elf  >_
//! Dateien       = /apps/files.elf     /
//! ```
//!
//! Comments (`#`), blank lines and malformed lines are ignored (and logged).
//! The override file replaces entries with the same name and appends new ones;
//! the order is the defaults order followed by new entries.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One configured launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherEntry {
    pub name: String,
    pub path: String,
    pub icon: String,
    /// Sort key (lower first, default 100).
    pub order: i32,
    /// `hidden=1` entries are discovered but not shown.
    pub hidden: bool,
}

/// One directory entry as reported by the VFS (ELF check + exec bit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_elf: bool,
    pub executable: bool,
}

/// Optional `<name>.meta` sidecar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub label: Option<String>,
    pub icon: Option<String>,
    pub order: Option<i32>,
    pub hidden: Option<bool>,
}

/// Parse a sidecar (`label=`, `icon=`, `order=`, `hidden=`; unknown keys ignored).
pub fn parse_meta(text: &str) -> Meta {
    let mut meta = Meta::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "label" if !value.is_empty() => meta.label = Some(String::from(value)),
            "icon" if !value.is_empty() => meta.icon = Some(String::from(value)),
            "order" => meta.order = value.parse().ok(),
            "hidden" => meta.hidden = Some(value == "1" || value.eq_ignore_ascii_case("true")),
            _ => {}
        }
    }
    meta
}

/// `nano.elf` -> `Nano`, `files` -> `Files`.
pub fn display_name(file: &str) -> String {
    let stem = file
        .strip_suffix(".elf")
        .or_else(|| file.strip_suffix(".ELF"))
        .unwrap_or(file);
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => {
            let mut name = String::new();
            name.push(first.to_ascii_uppercase());
            name.push_str(chars.as_str());
            name
        }
        None => String::from(file),
    }
}

/// Build the launcher list: directory discovery, sidecar metadata, then
/// `launcher.conf` overrides (same name or path), hidden filter, sort, cap 12.
pub fn build(
    dirs: &[(String, Vec<DirEntry>)],
    sidecars: &[(String, String)],
    config: &[LauncherEntry],
) -> Vec<LauncherEntry> {
    let mut entries: Vec<LauncherEntry> = Vec::new();
    for (dir, list) in dirs {
        for entry in list.iter() {
            if !(entry.is_elf || entry.executable || entry.name.ends_with(".elf")) {
                continue;
            }
            let path = if dir.ends_with('/') {
                format!("{dir}{}", entry.name)
            } else {
                format!("{dir}/{}", entry.name)
            };
            if entries.iter().any(|existing| existing.path == path) {
                continue;
            }
            let mut meta = Meta::default();
            if let Some((_, text)) = sidecars.iter().find(|(candidate, _)| candidate == &path) {
                meta = parse_meta(text);
            }
            entries.push(LauncherEntry {
                name: meta.label.unwrap_or_else(|| display_name(&entry.name)),
                path,
                icon: meta.icon.unwrap_or_default(),
                order: meta.order.unwrap_or(100),
                hidden: meta.hidden.unwrap_or(false),
            });
        }
    }
    for item in config {
        if let Some(slot) = entries
            .iter_mut()
            .find(|existing| existing.name == item.name || existing.path == item.path)
        {
            *slot = item.clone();
        } else {
            entries.push(item.clone());
        }
    }
    entries.retain(|entry| !entry.hidden);
    entries.sort_by(|a, b| a.order.cmp(&b.order).then(a.name.cmp(&b.name)));
    entries.truncate(12);
    entries
}

/// Parse one file. Invalid lines, empty names/paths and duplicates are skipped.
pub fn parse(text: &str) -> Vec<LauncherEntry> {
    let mut entries: Vec<LauncherEntry> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, rest)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let mut parts = rest.split_whitespace();
        let Some(path) = parts.next() else {
            continue;
        };
        if name.is_empty() || path.is_empty() {
            continue;
        }
        if entries.iter().any(|entry| entry.name == name) {
            continue;
        }
        let mut icon = String::new();
        let mut order = 100;
        let mut hidden = false;
        let mut first_option = true;
        for part in parts {
            if let Some((key, value)) = part.split_once('=') {
                match key {
                    "order" => order = value.parse().unwrap_or(100),
                    "hidden" => hidden = value == "1" || value.eq_ignore_ascii_case("true"),
                    _ => {}
                }
            } else if first_option {
                icon = String::from(part);
                first_option = false;
            }
        }
        entries.push(LauncherEntry {
            name: name.to_string(),
            path: path.to_string(),
            icon,
            order,
            hidden,
        });
    }
    entries
}

/// Defaults + override: same-name entries are replaced, new ones appended.
pub fn merge(defaults: &[LauncherEntry], overrides: &[LauncherEntry]) -> Vec<LauncherEntry> {
    let mut result = defaults.to_vec();
    for entry in overrides {
        if let Some(slot) = result
            .iter_mut()
            .find(|existing| existing.name == entry.name)
        {
            *slot = entry.clone();
        } else {
            result.push(entry.clone());
        }
    }
    result
}

/// Load both files and merge them (`None` = missing file).
pub fn load(defaults: Option<&str>, override_text: Option<&str>) -> Vec<LauncherEntry> {
    let defaults = defaults.map(parse).unwrap_or_default();
    let overrides = override_text.map(parse).unwrap_or_default();
    merge(&defaults, &overrides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn parses_names_paths_icons_and_ignores_comments() {
        let entries = parse(
            "# name = pfad [icon]\n\n  Terminal = /apps/terminal.elf  >_ \n\
             Dateien=/apps/files.elf /\n# kaputt\nkein_gleichheitszeichen\n= /x\nName =\n",
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "Terminal");
        assert_eq!(entries[0].path, "/apps/terminal.elf");
        assert_eq!(entries[0].icon, ">_");
        assert_eq!(entries[1].name, "Dateien");
        assert_eq!(entries[1].icon, "/");
    }

    #[test]
    fn duplicates_keep_the_first_entry() {
        let entries = parse("A = /a\nB = /b\nA = /c\n");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "/a");
    }

    #[test]
    fn override_replaces_same_names_and_appends_new_ones() {
        let defaults = parse("A = /a\nB = /b\n");
        let overrides = parse("B = /b2\nC = /c\n");
        let merged = merge(&defaults, &overrides);
        assert_eq!(
            merged.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["A", "B", "C"]
        );
        assert_eq!(merged[1].path, "/b2");
    }

    #[test]
    fn missing_files_mean_no_launchers() {
        assert!(load(None, None).is_empty());
        assert_eq!(load(None, Some("A = /a\n")).len(), 1);
    }
}
