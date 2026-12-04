//! Parser for the Linux `linux_dirent64` records returned by `getdents64`.
//!
//! ```text
//! struct linux_dirent64 {
//!     u64  d_ino;
//!     i64  d_off;
//!     u16  d_reclen;
//!     u8   d_type;
//!     char d_name[];   // NUL-terminated, NUL padded to 8 bytes
//! };
//! ```
//!
//! The kernel may split records across `getdents64` calls (only on buffer
//! boundaries, never *inside* a returned record), so the parser always works
//! on one buffer and rejects truncated tails instead of panicking.

/// One decoded directory record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record<'a> {
    pub ino: u64,
    pub off: i64,
    pub dtype: u8,
    pub name: &'a [u8],
}

/// Size of the fixed header before `d_name`.
pub const HEADER_LEN: usize = 19;

/// Decode the record starting at `offset`.
///
/// Returns `(record, next_offset)`. `None` means "incomplete/malformed tail";
/// the caller should fetch more data or stop.
pub fn parse(buf: &[u8], offset: usize) -> Option<(Record<'_>, usize)> {
    let rest = buf.get(offset..)?;
    if rest.len() < HEADER_LEN {
        return None;
    }
    let ino = u64::from_le_bytes(rest[0..8].try_into().ok()?);
    let off = i64::from_le_bytes(rest[8..16].try_into().ok()?);
    let reclen = u16::from_le_bytes([rest[16], rest[17]]) as usize;
    let dtype = rest[18];
    if reclen < HEADER_LEN || reclen > rest.len() {
        return None;
    }
    let name_field = &rest[HEADER_LEN..reclen];
    let name_len = name_field.iter().position(|byte| *byte == 0)?;
    Some((Record { ino, off, dtype, name: &name_field[..name_len] }, offset + reclen))
}

/// `true` for the `.`/`..` entries that `std::fs::ReadDir` hides.
pub fn is_dot(name: &[u8]) -> bool {
    name == b"." || name == b".."
}
