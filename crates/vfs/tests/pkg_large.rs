//! Large-file reads through the RKPK package root and the FileTable.
//!
//! Regression for the "valid ELF size but all-zero bytes" bug: the payload is
//! deliberately much larger than a sector/entry and starts with ELF magic.

use rkos_pkg::{BuildEntry, Pkg};
use rkos_vfs::{FileTable, FileTableState, Vfs, O_RDONLY};

const ELF_LEN: usize = 230_944;

fn payload() -> Vec<u8> {
    let mut data = vec![0u8; ELF_LEN];
    data[..4].copy_from_slice(b"\x7fELF");
    data[4] = 2; // ELFCLASS64
    data[5] = 1; // LE
    data[6] = 1;
    for (index, byte) in data.iter_mut().enumerate().skip(16) {
        *byte = (index as u8).wrapping_mul(37).wrapping_add(11);
    }
    data
}

fn package(data: &[u8]) -> Vec<u8> {
    Pkg::build(&[
        BuildEntry::executable("/system/start", b"start"),
        BuildEntry::executable("/apps/terminal.elf", data),
        BuildEntry::file("/etc/motd", b"motd\n"),
    ])
    .unwrap()
}

#[test]
fn read_file_returns_the_full_package_payload() {
    let original = payload();
    let image = package(&original);
    let pkg = Pkg::open(&image).unwrap();
    assert_eq!(
        pkg.entry("/apps/terminal.elf").unwrap().data_size as usize,
        ELF_LEN
    );
    let vfs = Vfs::from_pkg(pkg).unwrap();
    let read = vfs.read_file("/apps/terminal.elf").unwrap();
    assert_eq!(read.len(), ELF_LEN);
    assert_eq!(&read[..4], b"\x7fELF");
    assert_eq!(read, original);
}

#[test]
fn filetable_open_and_read_loop_returns_the_full_payload() {
    let original = payload();
    let image = package(&original);
    let pkg = Pkg::open(&image).unwrap();
    let vfs = Vfs::from_pkg(pkg).unwrap();
    let mut table = FileTableState::new(vfs);
    let fd = table.open("/apps/terminal.elf", O_RDONLY, 0).unwrap();
    let mut read = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let count = table.fd(fd).unwrap().read(&mut chunk).unwrap();
        if count == 0 {
            break;
        }
        read.extend_from_slice(&chunk[..count]);
    }
    assert_eq!(read.len(), ELF_LEN);
    assert_eq!(&read[..4], b"\x7fELF");
    assert_eq!(read, original);
}
