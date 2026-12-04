//! Host tests for the RKPK format.

use rkos_pkg::{
    build, BuildEntry, EntryKind, Pkg, PkgError, DATA_ALIGN, ENTRY_SIZE, HEADER_SIZE, MAGIC,
    VERSION,
};

fn sample() -> Vec<u8> {
    build(&[
        BuildEntry::executable("/system/start", b"\x7fELF-start"),
        BuildEntry::file("/system/desktop.elf", b"\x7fELF-desktop"),
        BuildEntry::file("/apps/terminal.elf", b"terminal"),
        BuildEntry::file("/etc/motd", b"hello rkos\n"),
        BuildEntry::file("/roms/tobu.gb", b"ROM"),
        BuildEntry::file("/modules/fat32.ko", b"module"),
        BuildEntry::file("/compat/linux/bin/busybox", b"ELF"),
    ])
    .unwrap()
}

#[test]
fn roundtrip_entries_sizes_and_flags() {
    let image = sample();
    assert_eq!(&image[0..4], &MAGIC);
    assert_eq!(u16::from_le_bytes([image[4], image[5]]), VERSION);
    assert_eq!(
        u32::from_le_bytes([image[12], image[13], image[14], image[15]]) as usize % DATA_ALIGN,
        0
    );

    let pkg = Pkg::open(&image).unwrap();
    assert_eq!(pkg.lookup("/system/start").unwrap(), b"\x7fELF-start");
    assert_eq!(pkg.lookup("/apps/terminal.elf").unwrap(), b"terminal");
    assert_eq!(pkg.lookup("/etc/motd").unwrap(), b"hello rkos\n");
    assert_eq!(pkg.lookup("/compat/linux/bin/busybox").unwrap(), b"ELF");
    assert!(pkg.entry("/system/start").unwrap().executable);
    assert!(!pkg.entry("/apps/terminal.elf").unwrap().executable);
    assert!(pkg.is_dir("/"));
    assert!(pkg.is_dir("/system"));
    assert!(pkg.is_dir("/apps"));
    assert!(!pkg.is_dir("/system/start"));
    assert_eq!(pkg.entry("/system/start").unwrap().data_size, 10);
    assert!(pkg.entry("/system/start").unwrap().executable);
}

#[test]
fn lookup_and_directory_lists() {
    let image = sample();
    let pkg = Pkg::open(&image).unwrap();
    assert_eq!(pkg.lookup("/missing"), None);
    assert_eq!(pkg.lookup("/system"), None, "directories have no payload");
    assert_eq!(pkg.list("/system/start").len(), 0);

    let root: Vec<String> = pkg.list("/").into_iter().map(|entry| entry.name).collect();
    assert_eq!(
        root,
        ["/apps", "/compat", "/etc", "/modules", "/roms", "/system"]
    );
    let system: Vec<String> = pkg
        .list("/system")
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(system, ["/system/desktop.elf", "/system/start"]);
    let apps = pkg.list("/apps");
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].kind, EntryKind::File);
    assert_eq!(apps[0].data_size, 8);

    // Parent directories are synthesised and the root is synthetic.
    assert_eq!(pkg.entry("/").unwrap().kind, EntryKind::Directory);
    assert_eq!(
        pkg.entry("/compat/linux/bin").unwrap().kind,
        EntryKind::Directory
    );
}

#[test]
fn data_entries_are_aligned() {
    let image = sample();
    let pkg = Pkg::open(&image).unwrap();
    let data_off = u32::from_le_bytes([image[12], image[13], image[14], image[15]]) as usize;
    for entry in pkg.entries() {
        if entry.kind != EntryKind::Directory {
            assert_eq!(entry.data_offset as usize % DATA_ALIGN, 0, "{}", entry.name);
            assert!(data_off + entry.data_offset as usize <= pkg.len());
        }
    }
}

#[test]
fn rejects_bad_magic_and_versions() {
    let mut image = sample();
    image[0] = b'X';
    assert_eq!(Pkg::open(&image).unwrap_err(), PkgError::BadMagic);

    let mut image = sample();
    image[4] = 9;
    assert_eq!(Pkg::open(&image).unwrap_err(), PkgError::UnsupportedVersion);

    assert_eq!(Pkg::open(&[]).unwrap_err(), PkgError::TruncatedHeader);
}

#[test]
fn rejects_truncated_header_table_and_data() {
    let mut image = sample();
    // Count larger than fits before data_off.
    let count = u32::from_le_bytes([image[8], image[9], image[10], image[11]]);
    image[8..12].copy_from_slice(&(count + 1000).to_le_bytes());
    assert_eq!(Pkg::open(&image).unwrap_err(), PkgError::TruncatedTable);

    let image = sample();
    assert_eq!(
        Pkg::open(&image[..HEADER_SIZE + 7]).unwrap_err(),
        PkgError::TruncatedData
    );

    let mut image = sample();
    image[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(Pkg::open(&image).unwrap_err(), PkgError::TruncatedData);
}

#[test]
fn rejects_crc_corruption() {
    let mut image = sample();
    let last = image.len() - 1;
    image[last] ^= 0x5A;
    assert_eq!(Pkg::open(&image).unwrap_err(), PkgError::BadChecksum);

    let mut image = sample();
    image[HEADER_SIZE + ENTRY_SIZE + 3] ^= 1;
    assert!(matches!(
        Pkg::open(&image).unwrap_err(),
        PkgError::BadChecksum | PkgError::InvalidEntry
    ));
}

#[test]
fn rejects_too_long_paths() {
    let long = format!("/{}", "a".repeat(60));
    assert_eq!(
        build(&[BuildEntry::file(&long, b"x")]).unwrap_err(),
        PkgError::InvalidPath
    );
}

#[test]
fn flags_and_empty_files() {
    let image = build(&[
        BuildEntry::executable("/system/start", b""),
        BuildEntry {
            path: "/etc/ro",
            data: b"ro",
            kind: EntryKind::File,
            executable: false,
            read_only: true,
        },
    ])
    .unwrap();
    let pkg = Pkg::open(&image).unwrap();
    assert!(pkg.entry("/system/start").unwrap().executable);
    assert!(pkg.entry("/etc/ro").unwrap().read_only);
    assert_eq!(pkg.lookup("/system/start").unwrap(), b"");
    assert_eq!(pkg.lookup("/etc/ro").unwrap(), b"ro");
}

#[test]
fn associated_wrappers_match_the_spec() {
    let image = Pkg::build(&[BuildEntry::file("/system/start", b"x")]).unwrap();
    let pkg = Pkg::open(&image).unwrap();
    assert!(pkg.is_dir("/system"));
    assert_eq!(pkg.entry("/system/start").unwrap().kind, EntryKind::File);
}
