//! Raw framebuffer description shared by drivers and the kernel.
//!
//! This is deliberately **not** a drawing library: no colours, fonts,
//! rectangles or scanline helpers. Userland/DE code owns the 2D layer and
//! consumes the framebuffer through `/dev/fb0` (see `docs/STRUCTURE.md`).

/// Pixel layout of a 32-bit framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FbFormat {
    /// 32-bit little endian `0x00RRGGBB` (XRGB8888, QEMU ramfb `XR24`).
    #[default]
    Rgb32,
    /// 32-bit little endian `0x00BBGGRR` (XBGR8888, some UEFI GOPs).
    Bgr32,
}

impl FbFormat {
    /// Bytes per pixel (both variants are 32 bpp).
    pub const fn bytes_per_pixel(self) -> u32 {
        4
    }

    /// Pack an `0x00RRGGBB` colour into the native framebuffer word.
    pub const fn pack(self, rgb: u32) -> u32 {
        match self {
            Self::Rgb32 => rgb & 0x00ff_ffff,
            // Swap the red and blue bytes.
            Self::Bgr32 => {
                ((rgb & 0x0000_00ff) << 16) | (rgb & 0x0000_ff00) | ((rgb & 0x00ff_0000) >> 16)
            }
        }
    }

    /// `true` when the memory word is stored as `0x00RRGGBB`.
    pub const fn is_rgb32(self) -> bool {
        matches!(self, Self::Rgb32)
    }
}

/// Geometry and address of a raw framebuffer surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FbInfo {
    /// Physical (= kernel virtual, identity mapped) address of pixel (0,0).
    pub addr: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Pixels per scanline (not bytes).
    pub stride_px: u32,
    /// Pixel layout.
    pub format: FbFormat,
}

impl FbInfo {
    /// Bytes per scanline.
    pub const fn stride_bytes(&self) -> u32 {
        self.stride_px * 4
    }

    /// Total byte size of the surface (`stride * height`).
    pub const fn size_bytes(&self) -> u64 {
        self.stride_bytes() as u64 * self.height as u64
    }

    /// Bytes touched by the last scanline (`stride * (height-1) + width*4`).
    pub const fn mapped_bytes(&self) -> usize {
        (self.stride_px as usize) * (self.height as usize).saturating_sub(1)
            + (self.width as usize) * 4
    }

    /// Basic sanity check (non-zero address/size, stride covers the width).
    pub const fn is_valid(&self) -> bool {
        self.addr != 0 && self.width > 0 && self.height > 0 && self.stride_px >= self.width
    }
}
