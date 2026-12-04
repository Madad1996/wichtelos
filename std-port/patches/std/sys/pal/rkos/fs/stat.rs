//! AArch64 Linux `struct stat` decoding.
//!
//! rkos returns the *generic* 64-bit `stat` layout (128 meaningful bytes,
//! 256-byte buffer in the ABI). Only the fields `std::fs` needs are decoded:
//!
//! | offset | field |
//! |-------:|-------|
//! | 0  | `st_dev` (u64) |
//! | 8  | `st_ino` (u64) |
//! | 16 | `st_mode` (u32) |
//! | 20 | `st_nlink` (u32) |
//! | 24 | `st_uid` (u32) |
//! | 28 | `st_gid` (u32) |
//! | 48 | `st_size` (i64) |
//! | 56 | `st_blksize` (u32) |
//! | 64 | `st_blocks` (i64) |
//! | 72 | `st_atime`/`st_atime_nsec` |
//! | 88 | `st_mtime`/`st_mtime_nsec` |
//! | 104 | `st_ctime`/`st_ctime_nsec` |

/// Size of the decoded stat structure in the rkos ABI.
pub const STAT_LEN: usize = 128;

/// The subset of `struct stat` used by the PAL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub size: u64,
    pub blksize: u32,
    pub blocks: u64,
    pub atime: (i64, i64),
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

fn u32_at(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn u64_at(buf: &[u8], off: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buf[off..off + 8]);
    u64::from_le_bytes(bytes)
}

fn i64_at(buf: &[u8], off: usize) -> i64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buf[off..off + 8]);
    i64::from_le_bytes(bytes)
}

/// Decode the first [`STAT_LEN`] bytes of a kernel `struct stat`.
///
/// Returns `None` for a short buffer (the caller passes a 256-byte array).
pub fn decode(buf: &[u8]) -> Option<Stat> {
    if buf.len() < STAT_LEN {
        return None;
    }
    Some(Stat {
        dev: u64_at(buf, 0),
        ino: u64_at(buf, 8),
        mode: u32_at(buf, 16),
        nlink: u32_at(buf, 20),
        uid: u32_at(buf, 24),
        gid: u32_at(buf, 28),
        rdev: u64_at(buf, 32),
        size: i64_at(buf, 48).max(0) as u64,
        blksize: u32_at(buf, 56),
        blocks: i64_at(buf, 64).max(0) as u64,
        atime: (i64_at(buf, 72), i64_at(buf, 80)),
        mtime: (i64_at(buf, 88), i64_at(buf, 96)),
        ctime: (i64_at(buf, 104), i64_at(buf, 112)),
    })
}
