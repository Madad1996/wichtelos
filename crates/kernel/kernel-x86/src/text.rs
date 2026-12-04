//! Tiny fixed-size string builder for screen lines (no heap).
//!
//! The kernel has no allocator in M1; every formatted line on the GOP screen is
//! rendered into one of these buffers first and then blitted with
//! `fb::Screen::draw_text`.

use core::fmt;

/// Longest screen line we render (bytes).
pub const LINE_CAP: usize = 160;

pub struct LineBuf {
    buf: [u8; LINE_CAP],
    len: usize,
}

impl LineBuf {
    pub const fn new() -> Self {
        Self {
            buf: [0; LINE_CAP],
            len: 0,
        }
    }

    pub fn as_str(&self) -> &str {
        // Only ASCII (plus potentially truncated UTF-8) is written here; the
        // formatter writes complete `&str` slices but may truncate at a byte
        // boundary, so use `from_utf8` and fall back to what is valid.
        core::str::from_utf8(&self.buf[..self.len])
            .or_else(|err| core::str::from_utf8(&self.buf[..err.valid_up_to()]))
            .unwrap_or("")
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl Default for LineBuf {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Write for LineBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let space = self.buf.len() - self.len;
        let count = s.len().min(space);
        self.buf[self.len..self.len + count].copy_from_slice(&s.as_bytes()[..count]);
        self.len += count;
        Ok(())
    }
}
