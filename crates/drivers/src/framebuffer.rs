//! Raw framebuffer access: address, stride and pixel format only.
//!
//! This module deliberately has no 2D primitives, fonts, colours or window
//! policy. It is the driver-level half of the `/dev/fb0` contract: the kernel
//! hands userland the surface, userland draws. [`RawFramebuffer::flush`] only
//! performs the cache maintenance a DMA-scanned framebuffer needs.
use core::ptr;

use rkos_common::{FbFormat, FbInfo};

/// A writable raw framebuffer view.
#[derive(Clone, Copy, Debug)]
pub struct RawFramebuffer {
    info: FbInfo,
}

impl RawFramebuffer {
    /// Create a raw view. Returns `None` for a null address or invalid geometry.
    pub fn new(info: FbInfo) -> Option<Self> {
        if info.is_valid() {
            Some(Self { info })
        } else {
            None
        }
    }

    /// Create from individual fields.
    pub fn from_parts(
        addr: u64,
        width: u32,
        height: u32,
        stride_px: u32,
        format: FbFormat,
    ) -> Option<Self> {
        Self::new(FbInfo {
            addr,
            width,
            height,
            stride_px,
            format,
        })
    }

    /// Geometry/format description.
    pub const fn info(&self) -> FbInfo {
        self.info
    }

    /// Physical (= virtual) base address.
    pub const fn addr(&self) -> u64 {
        self.info.addr
    }

    /// Width in pixels.
    pub const fn width(&self) -> u32 {
        self.info.width
    }

    /// Height in pixels.
    pub const fn height(&self) -> u32 {
        self.info.height
    }

    /// Pixels per scanline.
    pub const fn stride_px(&self) -> u32 {
        self.info.stride_px
    }

    /// Pixel layout.
    pub const fn format(&self) -> FbFormat {
        self.info.format
    }

    /// Write one pixel (`rgb` is `0x00RRGGBB`). Returns `false` when clipped.
    pub fn write_pixel(&mut self, x: u32, y: u32, rgb: u32) -> bool {
        if x >= self.info.width || y >= self.info.height {
            return false;
        }
        let offset = (y as usize) * (self.info.stride_px as usize) + x as usize;
        let address = self.info.addr as usize + offset * 4;
        let value = self.info.format.pack(rgb);
        // SAFETY: offset was bounds-checked against width/height/stride.
        unsafe { ptr::write_volatile(address as *mut u32, value) };
        true
    }

    /// Fill `width` pixels starting at `(x, y)` with `rgb` (clipped).
    pub fn fill_span(&mut self, x: u32, y: u32, width: u32, rgb: u32) {
        if y >= self.info.height || x >= self.info.width || width == 0 {
            return;
        }
        let count = width.min(self.info.width - x);
        let value = self.info.format.pack(rgb);
        let row = self.info.addr as usize + (y as usize) * (self.info.stride_px as usize) * 4;
        for index in 0..count as usize {
            // SAFETY: x + index < width and y < height.
            unsafe { ptr::write_volatile((row + (x as usize + index) * 4) as *mut u32, value) };
        }
    }

    /// Clean the data cache for the whole surface (QEMU/DMA scanout).
    pub fn flush(&self) {
        crate::cache::dc_clean_invalidate(self.info.addr as usize, self.info.mapped_bytes());
    }

    /// Clean the data cache for one clipped rectangle.
    pub fn flush_range(&self, x: u32, y: u32, width: u32, height: u32) {
        if width == 0 || height == 0 || x >= self.info.width || y >= self.info.height {
            return;
        }
        let w = width.min(self.info.width - x);
        let h = height.min(self.info.height - y);
        let stride_bytes = self.info.stride_px as usize * 4;
        let start = (y as usize) * stride_bytes + (x as usize) * 4;
        let len = (h as usize - 1) * stride_bytes + (w as usize) * 4;
        crate::cache::dc_clean_invalidate(self.info.addr as usize + start, len);
    }
}
