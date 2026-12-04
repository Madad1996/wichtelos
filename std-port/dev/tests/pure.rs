//! Unit tests for the pure (syscall-free) parts of the fs PAL:
//! `linux_dirent64` parsing and AArch64 `struct stat` decoding.

#![feature(io_error_more)]

use rkos_fs_pal_dev::sys::pal::rkos::fs::{dirent, stat};

fn record(ino: u64, off: i64, dtype: u8, name: &[u8]) -> Vec<u8> {
    let reclen = (19 + name.len() + 1 + 7) & !7;
    let mut rec = vec![0u8; reclen];
    rec[0..8].copy_from_slice(&ino.to_le_bytes());
    rec[8..16].copy_from_slice(&off.to_le_bytes());
    rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
    rec[18] = dtype;
    rec[19..19 + name.len()].copy_from_slice(name);
    rec
}

#[test]
fn dirent_parses_multiple_records() {
    let mut buf = Vec::new();
    buf.extend_from_slice(&record(1, 1, 4, b"."));
    buf.extend_from_slice(&record(2, 2, 4, b".."));
    buf.extend_from_slice(&record(7, 3, 8, b"motd"));
    buf.extend_from_slice(&record(8, 4, 10, b"a-very-long-file-name.txt"));

    let (first, next) = dirent::parse(&buf, 0).unwrap();
    assert_eq!((first.ino, first.dtype, first.name), (1, 4, &b"."[..]));
    assert!(dirent::is_dot(first.name));
    let (second, next2) = dirent::parse(&buf, next).unwrap();
    assert!(dirent::is_dot(second.name));
    let (third, next3) = dirent::parse(&buf, next2).unwrap();
    assert_eq!(third.name, b"motd");
    assert_eq!(third.off, 3);
    assert!(!dirent::is_dot(third.name));
    let (fourth, end) = dirent::parse(&buf, next3).unwrap();
    assert_eq!(fourth.name, b"a-very-long-file-name.txt");
    assert_eq!(end, buf.len());
    assert!(dirent::parse(&buf, end).is_none());
}

#[test]
fn dirent_rejects_malformed_tails() {
    let rec = record(1, 1, 8, b"x");
    // Truncated header.
    assert!(dirent::parse(&rec[..10], 0).is_none());
    // Truncated record.
    assert!(dirent::parse(&rec[..rec.len() - 1], 0).is_none());
    // reclen smaller than the header.
    let mut bad = rec.clone();
    bad[16..18].copy_from_slice(&4u16.to_le_bytes());
    assert!(dirent::parse(&bad, 0).is_none());
    // No NUL terminator in the name field.
    let mut no_nul = record(1, 1, 8, b"abc");
    for byte in no_nul[19..].iter_mut() {
        *byte = b'z';
    }
    assert!(dirent::parse(&no_nul, 0).is_none());
}

#[test]
fn dirent_handles_unaligned_sizes() {
    for name in [b"a".as_slice(), b"ab", b"abc", b"abcd", b"abcde", b"abcdefg"] {
        let rec = record(9, 9, 8, name);
        assert_eq!(rec.len() % 8, 0);
        let (parsed, next) = dirent::parse(&rec, 0).unwrap();
        assert_eq!(parsed.name, name);
        assert_eq!(next, rec.len());
    }
}

fn stat_buf() -> [u8; 256] {
    let mut buf = [0u8; 256];
    buf[0..8].copy_from_slice(&0x1234u64.to_le_bytes()); // dev
    buf[8..16].copy_from_slice(&42u64.to_le_bytes()); // ino
    buf[16..20].copy_from_slice(&0o100644u32.to_le_bytes()); // mode
    buf[20..24].copy_from_slice(&2u32.to_le_bytes()); // nlink
    buf[24..28].copy_from_slice(&1000u32.to_le_bytes()); // uid
    buf[28..32].copy_from_slice(&1000u32.to_le_bytes()); // gid
    buf[48..56].copy_from_slice(&123i64.to_le_bytes()); // size
    buf[56..60].copy_from_slice(&4096u32.to_le_bytes()); // blksize
    buf[64..72].copy_from_slice(&1i64.to_le_bytes()); // blocks
    buf[72..80].copy_from_slice(&11i64.to_le_bytes()); // atime
    buf[80..88].copy_from_slice(&12i64.to_le_bytes());
    buf[88..96].copy_from_slice(&21i64.to_le_bytes()); // mtime
    buf[96..104].copy_from_slice(&22i64.to_le_bytes());
    buf
}

#[test]
fn stat_decodes_aarch64_layout() {
    let buf = stat_buf();
    let stat = stat::decode(&buf).unwrap();
    assert_eq!(stat.dev, 0x1234);
    assert_eq!(stat.ino, 42);
    assert_eq!(stat.mode, 0o100644);
    assert_eq!(stat.nlink, 2);
    assert_eq!(stat.uid, 1000);
    assert_eq!(stat.gid, 1000);
    assert_eq!(stat.size, 123);
    assert_eq!(stat.blksize, 4096);
    assert_eq!(stat.blocks, 1);
    assert_eq!(stat.atime, (11, 12));
    assert_eq!(stat.mtime, (21, 22));
    assert!(stat::decode(&buf[..64]).is_none());
}
