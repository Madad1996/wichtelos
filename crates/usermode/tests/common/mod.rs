//! Shared synthetic-ELF helpers for the host integration tests.
#![allow(dead_code)]

pub const PT_LOAD: u32 = 1;
pub const PT_DYNAMIC: u32 = 2;
pub const PT_INTERP: u32 = 3;

pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

pub const EM_AARCH64: u16 = 183;
pub const ET_EXEC: u16 = 2;
pub const ET_DYN: u16 = 3;

#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub p_type: u32,
    pub flags: u32,
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
}

impl Seg {
    pub fn load(flags: u32, offset: u64, vaddr: u64, filesz: u64, memsz: u64) -> Self {
        Self {
            p_type: PT_LOAD,
            flags,
            offset,
            vaddr,
            filesz,
            memsz,
        }
    }
}

fn put_u16(buf: &mut [u8], off: usize, value: u16) {
    buf[off..off + 2].copy_from_slice(&value.to_le_bytes());
}
fn put_u32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}
fn put_u64(buf: &mut [u8], off: usize, value: u64) {
    buf[off..off + 8].copy_from_slice(&value.to_le_bytes());
}

/// Build a tiny ELF64 image. `payload` entries are `(file offset, bytes)`.
pub fn build(e_type: u16, entry: u64, segments: &[Seg], payload: &[(usize, &[u8])]) -> Vec<u8> {
    let mut size = 64 + segments.len() * 56;
    for segment in segments {
        size = size.max(segment.offset as usize + segment.filesz as usize);
    }
    for (offset, bytes) in payload {
        size = size.max(*offset + bytes.len());
    }
    size = size.max(0x200);
    let mut image = vec![0u8; size];
    // Payload first: the ELF header and program headers are written on top so
    // a segment starting at file offset 0 keeps a valid header in the image.
    for (offset, bytes) in payload {
        image[*offset..*offset + bytes.len()].copy_from_slice(bytes);
    }
    image[..4].copy_from_slice(b"\x7fELF");
    image[4] = 2; // ELFCLASS64
    image[5] = 1; // little endian
    image[6] = 1; // version
    put_u16(&mut image, 16, e_type);
    put_u16(&mut image, 18, EM_AARCH64);
    put_u32(&mut image, 20, 1); // e_version
    put_u64(&mut image, 24, entry);
    put_u64(&mut image, 32, 64); // e_phoff
    put_u16(&mut image, 52, 64); // e_ehsize
    put_u16(&mut image, 54, 56); // e_phentsize
    put_u16(&mut image, 56, segments.len() as u16);
    put_u16(&mut image, 58, 64); // e_shentsize
    for (index, segment) in segments.iter().enumerate() {
        let base = 64 + index * 56;
        put_u32(&mut image, base, segment.p_type);
        put_u32(&mut image, base + 4, segment.flags);
        put_u64(&mut image, base + 8, segment.offset);
        put_u64(&mut image, base + 16, segment.vaddr);
        put_u64(&mut image, base + 24, segment.vaddr);
        put_u64(&mut image, base + 32, segment.filesz);
        put_u64(&mut image, base + 40, segment.memsz);
        put_u64(&mut image, base + 48, 0x1000);
    }
    image
}

pub fn rela(offset: u64, kind: u32, addend: i64) -> [u8; 24] {
    let mut bytes = [0u8; 24];
    bytes[0..8].copy_from_slice(&offset.to_le_bytes());
    bytes[8..16].copy_from_slice(&(kind as u64).to_le_bytes());
    bytes[16..24].copy_from_slice(&addend.to_le_bytes());
    bytes
}

pub fn dynamic(entries: &[(i64, u64)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(entries.len() * 16);
    for (tag, value) in entries {
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}
