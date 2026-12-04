//! `fstat` encoding: the arm64 Linux `struct stat` layout userland reads.
//!
//! The files app (and terminal shell) decode `st_mode` from bytes 16..20 and
//! `st_size` from bytes 48..56; a wrong offset or missing `S_IFDIR` bit makes
//! directory navigation fail silently.

mod common;

use common::*;
use rkos_linux_abi::abi::NR;
use rkos_linux_abi::Errno;

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

fn mode(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[16..20].try_into().unwrap())
}

fn size(bytes: &[u8]) -> i64 {
    i64::from_le_bytes(bytes[48..56].try_into().unwrap())
}

#[test]
fn fstat_encodes_regular_file_metadata() {
    let mut h = Harness::new();
    let fd = h.files.add_file(b"hallo welt");
    let address = h.user_buf(128);
    assert_eq!(h.call(NR::fstat, [fd as u64, address, 0, 0, 0, 0]), Ok(0));
    let bytes = h.get(address, 128);
    assert_eq!(mode(&bytes) & S_IFMT, S_IFREG);
    assert_eq!(mode(&bytes) & 0o7777, 0o644);
    assert_eq!(size(&bytes), 10);
    // st_ino at 8, st_nlink at 20, st_blksize at 56, st_blocks at 64.
    assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 1);
    assert_eq!(u32::from_le_bytes(bytes[20..24].try_into().unwrap()), 1);
    assert_eq!(i32::from_le_bytes(bytes[56..60].try_into().unwrap()), 4096);
    assert_eq!(i64::from_le_bytes(bytes[64..72].try_into().unwrap()), 1);
}

#[test]
fn fstat_reports_directories_with_s_ifdir() {
    let mut h = Harness::new();
    let fd = h.files.add_dir(&[]);
    let address = h.user_buf(128);
    assert_eq!(h.call(NR::fstat, [fd as u64, address, 0, 0, 0, 0]), Ok(0));
    let bytes = h.get(address, 128);
    assert_eq!(
        mode(&bytes) & S_IFMT,
        S_IFDIR,
        "directory mode is {:#o}",
        mode(&bytes)
    );
    assert!(h.files.file(fd).is_dir);
}

#[test]
fn fstat_rejects_bad_descriptors_and_null_buffers() {
    let mut h = Harness::new();
    let address = h.user_buf(128);
    assert_eq!(
        h.call(NR::fstat, [99, address, 0, 0, 0, 0]),
        Err(Errno::BadF)
    );
    let fd = h.files.add_file(b"x");
    assert_eq!(
        h.call(NR::fstat, [fd as u64, 0, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
}
