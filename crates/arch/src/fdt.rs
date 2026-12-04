//! Minimal flattened device tree (FDT/DTB) reader: just enough to discover the
//! RAM size on the `-kernel` bring-up path, where QEMU passes the DTB in `x0`.
//!
//! The blob is big-endian and lives in RAM. We validate the magic, the total
//! size and the structure/strings ranges before touching anything, walk the
//! structure block once, and return the first `memory` node's `reg` property.
#![allow(dead_code)]

const FDT_MAGIC: u32 = 0xd00dfeed;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;

/// Hard cap for a DTB we are willing to parse (QEMU's virt DTB is ~1 MiB).
const MAX_DTB_SIZE: usize = 4 * 1024 * 1024;
/// Hard cap for structure-block tokens, so a corrupt blob cannot loop forever.
const MAX_TOKENS: usize = 100_000;

fn be32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn be64(data: &[u8], off: usize) -> Option<u64> {
    let b = data.get(off..off + 8)?;
    Some(u64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

/// Parse a DTB at `addr` and return `(base, size)` of its `memory` node.
///
/// # Safety
/// `addr` must be readable for the length declared in the blob header; the
/// caller is responsible for the pointer being a DTB (we validate the magic).
pub unsafe fn memory_region(addr: u64) -> Option<(u64, u64)> {
    if addr == 0 || addr & 7 != 0 {
        return None;
    }
    let ptr = addr as *const u8;
    // Read the header (40 bytes) first: magic and total size gate everything.
    let mut header = [0u8; 40];
    for (i, byte) in header.iter_mut().enumerate() {
        *byte = core::ptr::read_volatile(ptr.add(i));
    }
    let magic = be32(&header, 0)?;
    if magic != FDT_MAGIC {
        return None;
    }
    let total = be32(&header, 4)? as usize;
    if total < 40 || total > MAX_DTB_SIZE {
        return None;
    }
    let off_struct = be32(&header, 8)? as usize;
    let off_strings = be32(&header, 12)? as usize;
    let size_strings = be32(&header, 32)? as usize;
    if off_struct >= total || off_strings >= total || size_strings > total {
        return None;
    }

    let data = core::slice::from_raw_parts(ptr, total);
    let strings = data.get(off_strings..off_strings + size_strings)?;
    let mut pos = off_struct;
    let mut depth = 0usize;
    let mut in_memory = false;
    let mut tokens = 0usize;

    while tokens < MAX_TOKENS {
        tokens += 1;
        let token = be32(data, pos)?;
        pos += 4;
        match token {
            FDT_BEGIN_NODE => {
                // NUL-terminated name, padded to 4 bytes.
                let start = pos;
                let mut end = start;
                while *data.get(end)? != 0 {
                    end += 1;
                    if end - start > 256 {
                        return None;
                    }
                }
                let name = &data[start..end];
                pos = (end + 1 + 3) & !3;
                depth += 1;
                if name.starts_with(b"memory") {
                    in_memory = true;
                }
            }
            FDT_END_NODE => {
                if depth == 0 {
                    return None;
                }
                if in_memory {
                    // The memory node ended without a usable reg property.
                    in_memory = false;
                }
                depth -= 1;
            }
            FDT_PROP => {
                let len = be32(data, pos)? as usize;
                let name_off = be32(data, pos + 4)? as usize;
                pos += 8;
                let value = data.get(pos..pos + len)?;
                pos = (pos + len + 3) & !3;
                if in_memory && depth >= 2 {
                    let name = strings.get(name_off..).and_then(|s| {
                        let end = s.iter().position(|&b| b == 0)?;
                        Some(&s[..end])
                    });
                    if name == Some(b"reg".as_slice()) {
                        return parse_reg(value);
                    }
                }
            }
            FDT_NOP => {}
            FDT_END => break,
            _ => return None,
        }
    }
    None
}

/// Decode a `reg` property: 2 address cells + 2 size cells (arm64 default).
fn parse_reg(value: &[u8]) -> Option<(u64, u64)> {
    let (addr, size) = match value.len() {
        16 => (be64(value, 0)?, be64(value, 8)?),
        8 => (be32(value, 0)? as u64, be32(value, 4)? as u64),
        _ => return None,
    };
    if size == 0 || size > 1024u64 * 1024 * 1024 * 1024 {
        return None;
    }
    Some((addr, size))
}
