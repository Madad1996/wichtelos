//! A writable view over one XRGB8888 shared-memory surface.

use rkos_gfx::{Color, Framebuffer, PixelFormat};

/// One XRGB8888 pixel buffer with its geometry.
pub struct SurfaceBuffer<'a> {
    data: &'a mut [u8],
    width: u32,
    height: u32,
    stride: u32,
}

impl<'a> SurfaceBuffer<'a> {
    /// Wrap a byte slice; returns `None` for invalid geometry.
    pub fn new(data: &'a mut [u8], width: u32, height: u32, stride: u32) -> Option<Self> {
        if width == 0 || height == 0 || stride < width.saturating_mul(4) || stride % 4 != 0 {
            return None;
        }
        if data.len() < stride as usize * height as usize {
            return None;
        }
        Some(Self {
            data,
            width,
            height,
            stride,
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Stride in bytes.
    pub const fn stride(&self) -> u32 {
        self.stride
    }

    /// Raw pixels as `0x00RRGGBB`.
    pub fn pixels(&self) -> &[u32] {
        // SAFETY: the constructor validated the byte range; mmap/memfd and
        // the mock buffers are 4-byte aligned. `u32` has no invalid values.
        unsafe { core::slice::from_raw_parts(self.data.as_ptr() as *const u32, self.stride as usize * self.height as usize / 4) }
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: see `pixels`; the slice is exclusively borrowed.
        unsafe { core::slice::from_raw_parts_mut(self.data.as_mut_ptr() as *mut u32, self.stride as usize * self.height as usize / 4) }
    }

    /// Set one pixel (XRGB8888). Returns `false` outside the surface.
    pub fn set_pixel(&mut self, x: i32, y: i32, color: u32) -> bool {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return false;
        }
        let index = y as usize * (self.stride as usize / 4) + x as usize;
        if let Some(pixel) = self.pixels_mut().get_mut(index) {
            *pixel = color & 0x00ff_ffff;
            true
        } else {
            false
        }
    }

    /// Fill the whole surface.
    pub fn clear(&mut self, color: u32) {
        for pixel in self.pixels_mut() {
            *pixel = color & 0x00ff_ffff;
        }
    }

    /// A `rkos-gfx` view for the existing desktop drawing helpers.
    ///
    /// Shared-memory surfaces live in ordinary RAM, so the view uses
    /// non-volatile stores ([`Framebuffer::new_ram`]); that is what makes
    /// full-window redraws fast under emulation.
    pub fn framebuffer(&mut self) -> Option<Framebuffer> {
        // SAFETY: the buffer is writable for this borrow; the mock and mmap
        // allocations are 4-byte aligned, and the geometry was validated.
        // The returned view cannot outlive this borrow (its lifetime is
        // erased, but `SurfaceBuffer` owns the only path to the memory).
        unsafe {
            Framebuffer::new_ram(
                self.data.as_mut_ptr(),
                self.width as usize,
                self.height as usize,
                self.stride as usize / 4,
                PixelFormat::Rgb32,
            )
        }
    }

    /// Convenience for `rkos_gfx::Color` values.
    pub fn clear_color(&mut self, color: Color) {
        self.clear(color.to_rgb32());
    }
}
