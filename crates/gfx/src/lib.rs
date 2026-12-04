//! `rkos-gfx` - a small, dependency-free 2D graphics layer for the rkos
//! AArch64 kernel.
//!
//! Everything is drawn into a [`Framebuffer`], which is nothing but a raw
//! pointer, a width, a height, a row stride and a [`PixelFormat`]. That keeps
//! the crate usable both on the bare metal (the QEMU `ramfb` linear
//! framebuffer) and on the host (tests and the `render` example) without any
//! platform code.
//!
//! Features:
//!
//! * pixel get/set, [`Framebuffer::clear`], [`Framebuffer::fill_rect`]
//! * Bresenham lines with exact viewport clipping ([`Framebuffer::draw_line`])
//! * circles, blits and RGB565/RGBA8888 bitmaps (with alpha blending)
//! * an embedded 8x16 ASCII font ([`font`]) for [`Framebuffer::draw_text`]
//! * scrolling
//!
//! All drawing operations clip silently: an out-of-bounds pixel is simply not
//! drawn. No drawing call panics, no matter how nonsensical the coordinates.
//!
//! # Pixel formats
//!
//! * [`PixelFormat::Rgb32`] - 32 bpp little endian `0x00RRGGBB` (`XRGB8888`,
//!   which is what QEMU `ramfb` calls `XR24`).
//! * [`PixelFormat::Bgr32`] - 32 bpp little endian `0x00BBGGRR` (`XBGR8888`).
//! * [`PixelFormat::Rgb565`] - 16 bpp little endian `RRRRRGGGGGGBBBBB`.
//!
//! # Safety
//!
//! [`Framebuffer::new`] is `unsafe`: the caller must guarantee that the memory
//! range described by the arguments is valid, writable and aligned for the
//! selected pixel format (4-byte alignment for the 32 bpp formats, 2-byte for
//! RGB565). The framebuffer is intentionally `Send` so it can be stored across
//! kernel contexts; it is not `Sync`.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_op_in_unsafe_fn)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_sign_loss)]
#![allow(clippy::cast_lossless)]

extern crate alloc;

pub mod font;
pub mod shader;
pub mod ttf;
pub mod font_inter;

use core::ptr;

pub use shader::PostShader;

/// Width of one glyph cell in pixels.
pub const GLYPH_WIDTH: i32 = font::FONT_WIDTH as i32;
/// Height of one glyph cell in pixels.
pub const GLYPH_HEIGHT: i32 = font::FONT_HEIGHT as i32;

/// Largest supported glyph scale factor (guards against accidental huge loops).
const MAX_SCALE: i32 = 32;

/// Pixel layout of a framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// 32 bpp, little endian `0x00RRGGBB` (XRGB8888, QEMU `ramfb` `XR24`).
    Rgb32,
    /// 32 bpp, little endian `0x00BBGGRR` (XBGR8888).
    Bgr32,
    /// 16 bpp, little endian `RRRRRGGGGGGBBBBB`.
    Rgb565,
}

impl PixelFormat {
    /// Bytes per pixel.
    #[inline]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb32 | Self::Bgr32 => 4,
            Self::Rgb565 => 2,
        }
    }
}

/// A colour with 8 bits per channel.
///
/// Drawing operations ignore `a` unless alpha blending is requested
/// (RGBA bitmaps and [`Color::blend_over`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Color {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
    /// Alpha channel (`255` = opaque).
    pub a: u8,
}

impl Color {
    /// Opaque black.
    pub const BLACK: Self = Self::rgb(0x00, 0x00, 0x00);
    /// Opaque white.
    pub const WHITE: Self = Self::rgb(0xff, 0xff, 0xff);
    /// Opaque red.
    pub const RED: Self = Self::rgb(0xff, 0x00, 0x00);
    /// Opaque green.
    pub const GREEN: Self = Self::rgb(0x00, 0xff, 0x00);
    /// Opaque blue.
    pub const BLUE: Self = Self::rgb(0x00, 0x00, 0xff);
    /// Opaque yellow.
    pub const YELLOW: Self = Self::rgb(0xff, 0xff, 0x00);
    /// Opaque cyan.
    pub const CYAN: Self = Self::rgb(0x00, 0xff, 0xff);
    /// Opaque magenta.
    pub const MAGENTA: Self = Self::rgb(0xff, 0x00, 0xff);
    /// Opaque mid grey.
    pub const GRAY: Self = Self::rgb(0x80, 0x80, 0x80);

    /// Default foreground for the framebuffer text console.
    ///
    /// The console palette lives in the graphics layer so the kernel only
    /// references semantic names; UI/theme policy stays out of `kernel/src`.
    pub const CONSOLE_FG: Self = Self::rgb(0xd8, 0xe4, 0xf0);
    /// Default background for the framebuffer text console.
    pub const CONSOLE_BG: Self = Self::rgb(0x0a, 0x0e, 0x14);
    /// Default cursor/accent colour for the framebuffer text console.
    pub const CONSOLE_CURSOR: Self = Self::rgb(0x3d, 0xff, 0x8b);

    /// Build an opaque colour from red/green/blue bytes.
    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 0xff }
    }

    /// Build a colour with an explicit alpha value.
    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Build an opaque colour from a `0xRRGGBB` literal.
    #[inline]
    pub const fn hex(rgb: u32) -> Self {
        Self::rgb(
            ((rgb >> 16) & 0xff) as u8,
            ((rgb >> 8) & 0xff) as u8,
            (rgb & 0xff) as u8,
        )
    }

    /// Pack into `0x00RRGGBB`.
    #[inline]
    pub const fn to_rgb32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Unpack from `0x00RRGGBB` (the top byte is ignored).
    #[inline]
    pub const fn from_rgb32(value: u32) -> Self {
        Self::rgb(
            ((value >> 16) & 0xff) as u8,
            ((value >> 8) & 0xff) as u8,
            (value & 0xff) as u8,
        )
    }

    /// Pack into `0x00BBGGRR`.
    #[inline]
    pub const fn to_bgr32(self) -> u32 {
        ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    /// Unpack from `0x00BBGGRR` (the top byte is ignored).
    #[inline]
    pub const fn from_bgr32(value: u32) -> Self {
        Self::rgb(
            (value & 0xff) as u8,
            ((value >> 8) & 0xff) as u8,
            ((value >> 16) & 0xff) as u8,
        )
    }

    /// Pack into a 16 bpp `RGB565` value.
    #[inline]
    pub const fn to_rgb565(self) -> u16 {
        (((self.r as u16) >> 3) << 11) | (((self.g as u16) >> 2) << 5) | ((self.b as u16) >> 3)
    }

    /// Unpack from an `RGB565` value (bit replication to 8 bits per channel).
    #[inline]
    pub const fn from_rgb565(value: u16) -> Self {
        let r5 = (value >> 11) & 0x1f;
        let g6 = (value >> 5) & 0x3f;
        let b5 = value & 0x1f;
        let r = ((r5 << 3) | (r5 >> 2)) as u8;
        let g = ((g6 << 2) | (g6 >> 4)) as u8;
        let b = ((b5 << 3) | (b5 >> 2)) as u8;
        Self::rgb(r, g, b)
    }

    /// Alpha-blend `self` over `background` (source-over, non-premultiplied).
    ///
    /// Opaque sources are returned unchanged; fully transparent sources return
    /// the background. The result is always opaque.
    #[inline]
    pub fn blend_over(self, background: Self) -> Self {
        if self.a == 0xff {
            return Self::rgb(self.r, self.g, self.b);
        }
        if self.a == 0 {
            return Self::rgb(background.r, background.g, background.b);
        }
        let a = self.a as u32;
        let inv = 255 - a;
        let blend =
            |fg: u8, bg: u8| -> u8 { ((fg as u32 * a + bg as u32 * inv + 127) / 255) as u8 };
        Self::rgb(
            blend(self.r, background.r),
            blend(self.g, background.g),
            blend(self.b, background.b),
        )
    }
}

/// Pixel layout of an in-memory bitmap passed to [`Framebuffer::draw_bitmap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitmapFormat {
    /// 16 bpp little endian `RGB565`.
    Rgb565,
    /// 32 bpp little endian `RGBA8888` (byte order `R, G, B, A`).
    Rgba8888,
}

impl BitmapFormat {
    /// Bytes per source pixel.
    #[inline]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb565 => 2,
            Self::Rgba8888 => 4,
        }
    }
}

/// A rectangular view onto a linear framebuffer.
///
/// `stride_px` is the distance between the starts of two rows in pixels; it
/// may be larger than `width` (padding), but never smaller.
pub struct Framebuffer {
    ptr: *mut u8,
    width: usize,
    height: usize,
    stride_px: usize,
    format: PixelFormat,
    /// Whether pixel accesses must go through `read_volatile`/`write_volatile`.
    ///
    /// This is `true` for device/MMIO framebuffers (the QEMU `ramfb` surface,
    /// `/dev/fb0`) and `false` for ordinary RAM buffers (the compositor
    /// backbuffer, application surfaces). Volatile stores cannot be merged by
    /// the compiler and are dramatically slower under emulation, so RAM
    /// buffers use plain stores and row-wise `fill`/`copy_from_slice`.
    volatile: bool,
}

// The framebuffer is owned by a single kernel context at a time; `Send` makes
// it possible to hand it to another core later. `Sync` is deliberately not
// implemented.
unsafe impl Send for Framebuffer {}

impl Framebuffer {
    /// Create a framebuffer view over `ptr`.
    ///
    /// Returns `None` if the pointer is null, a dimension is zero, the stride
    /// is smaller than the width, or the described memory range would not fit
    /// into `usize`.
    ///
    /// # Safety
    ///
    /// * `ptr` must point to `height * stride_px` pixels of valid, writable
    ///   memory that stays alive as long as the returned value.
    /// * `ptr` must be aligned to 4 bytes for `Rgb32`/`Bgr32` and to 2 bytes
    ///   for `Rgb565`.
    /// * No other reference may mutate the same pixels while this value is
    ///   used (the framebuffer's draw methods use volatile writes for MMIO
    ///   surfaces and plain stores for RAM surfaces).
    ///
    /// This constructor models a memory-mapped device (MMIO): every pixel
    /// access is volatile. For heap/static RAM buffers use
    /// [`Framebuffer::new_ram`] or [`Framebuffer::from_slice`], which are
    /// considerably faster.
    pub unsafe fn new(
        ptr: *mut u8,
        width: usize,
        height: usize,
        stride_px: usize,
        format: PixelFormat,
    ) -> Option<Self> {
        // SAFETY: forwarded to the caller (see above).
        unsafe { Self::from_raw(ptr, width, height, stride_px, format, true) }
    }

    /// Create a framebuffer view over ordinary, non-volatile RAM.
    ///
    /// Identical to [`Framebuffer::new`] except that the drawing methods use
    /// ordinary loads/stores (and row-wise `fill`/`copy_from_slice`).
    ///
    /// # Safety
    ///
    /// * `ptr` must point to `height * stride_px` pixels of valid, writable
    ///   memory that stays alive as long as the returned value.
    /// * `ptr` must be aligned to 4 bytes for `Rgb32`/`Bgr32` and to 2 bytes
    ///   for `Rgb565`.
    /// * No other reference may access the same pixels while this value is
    ///   used.
    pub unsafe fn new_ram(
        ptr: *mut u8,
        width: usize,
        height: usize,
        stride_px: usize,
        format: PixelFormat,
    ) -> Option<Self> {
        // SAFETY: forwarded to the caller (see above).
        unsafe { Self::from_raw(ptr, width, height, stride_px, format, false) }
    }

    /// Create a RAM framebuffer view over a `u32` pixel slice.
    ///
    /// The slice must hold at least `stride_px * height` pixels and is
    /// interpreted as `Rgb32` or `Bgr32` (4 bytes per pixel); sampling an
    /// `Rgb565` view from a `u32` slice is rejected.
    ///
    /// # Safety
    ///
    /// The slice must stay alive and must not be accessed through another
    /// reference for as long as the returned view is used. The caller keeps
    /// ownership; the view only borrows the memory.
    pub unsafe fn from_slice(
        pixels: &mut [u32],
        width: usize,
        height: usize,
        stride_px: usize,
        format: PixelFormat,
    ) -> Option<Self> {
        if format.bytes_per_pixel() != 4 {
            return None;
        }
        let required = stride_px.checked_mul(height)?;
        if pixels.len() < required {
            return None;
        }
        // SAFETY: a `&mut [u32]` is 4-byte aligned and `required` pixels are
        // available; the validity/lifetime requirements are the caller's.
        unsafe {
            Self::from_raw(
                pixels.as_mut_ptr().cast::<u8>(),
                width,
                height,
                stride_px,
                format,
                false,
            )
        }
    }

    /// Shared geometry validation for the constructors.
    ///
    /// # Safety
    ///
    /// The caller must guarantee the memory described by `ptr`/geometry (see
    /// [`Framebuffer::new`]).
    unsafe fn from_raw(
        ptr: *mut u8,
        width: usize,
        height: usize,
        stride_px: usize,
        format: PixelFormat,
        volatile: bool,
    ) -> Option<Self> {
        if ptr.is_null()
            || width == 0
            || height == 0
            || stride_px < width
            || width > i32::MAX as usize
            || height > i32::MAX as usize
        {
            return None;
        }
        let row_bytes = stride_px.checked_mul(format.bytes_per_pixel())?;
        row_bytes.checked_mul(height)?;
        Some(Self {
            ptr,
            width,
            height,
            stride_px,
            format,
            volatile,
        })
    }

    /// Whether this view uses volatile accesses (an MMIO/device surface).
    #[inline]
    pub const fn is_volatile(&self) -> bool {
        self.volatile
    }

    /// Pixel width.
    #[inline]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Pixel height.
    #[inline]
    pub const fn height(&self) -> usize {
        self.height
    }

    /// Row stride in pixels.
    #[inline]
    pub const fn stride_px(&self) -> usize {
        self.stride_px
    }

    /// Pixel format.
    #[inline]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Bytes per pixel.
    #[inline]
    pub const fn bytes_per_pixel(&self) -> usize {
        self.format.bytes_per_pixel()
    }

    /// Total number of bytes described by this view (including padding).
    #[inline]
    pub const fn byte_len(&self) -> usize {
        // `new` validated that this multiplication does not overflow.
        self.stride_px * self.bytes_per_pixel() * self.height
    }

    /// Raw pointer to the first pixel.
    #[inline]
    pub const fn as_ptr(&self) -> *const u8 {
        self.ptr
    }

    /// Mutable raw pointer to the first pixel.
    #[inline]
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }

    /// Pixel index (`y * stride + x`) for in-bounds coordinates.
    #[inline]
    fn pixel_offset(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 {
            return None;
        }
        let x = x as usize;
        let y = y as usize;
        if x >= self.width || y >= self.height {
            return None;
        }
        y.checked_mul(self.stride_px)?.checked_add(x)
    }

    /// Write one pixel; the offset is guaranteed to be in bounds by callers.
    #[inline]
    unsafe fn write_at(&mut self, offset: usize, color: Color) {
        match self.format {
            PixelFormat::Rgb32 => {
                let p = unsafe { self.ptr.add(offset * 4) } as *mut u32;
                if self.volatile {
                    // SAFETY: in bounds; device memory needs a volatile store.
                    unsafe { ptr::write_volatile(p, color.to_rgb32()) };
                } else {
                    // SAFETY: in bounds; the buffer is ordinary RAM and is
                    // exclusively borrowed.
                    unsafe { p.write(color.to_rgb32()) };
                }
            }
            PixelFormat::Bgr32 => {
                let p = unsafe { self.ptr.add(offset * 4) } as *mut u32;
                if self.volatile {
                    // SAFETY: see above.
                    unsafe { ptr::write_volatile(p, color.to_bgr32()) };
                } else {
                    // SAFETY: see above.
                    unsafe { p.write(color.to_bgr32()) };
                }
            }
            PixelFormat::Rgb565 => {
                let p = unsafe { self.ptr.add(offset * 2) } as *mut u16;
                if self.volatile {
                    // SAFETY: see above.
                    unsafe { ptr::write_volatile(p, color.to_rgb565()) };
                } else {
                    // SAFETY: see above.
                    unsafe { p.write(color.to_rgb565()) };
                }
            }
        }
    }

    /// Read one pixel; offset must be in bounds.
    #[inline]
    unsafe fn read_at(&self, offset: usize) -> Color {
        match self.format {
            PixelFormat::Rgb32 => {
                let p = unsafe { self.ptr.add(offset * 4) } as *const u32;
                let raw = if self.volatile {
                    // SAFETY: in bounds; device memory needs a volatile load.
                    unsafe { ptr::read_volatile(p) }
                } else {
                    // SAFETY: in bounds; ordinary RAM, exclusive borrow.
                    unsafe { p.read() }
                };
                Color::from_rgb32(raw)
            }
            PixelFormat::Bgr32 => {
                let p = unsafe { self.ptr.add(offset * 4) } as *const u32;
                let raw = if self.volatile {
                    // SAFETY: see above.
                    unsafe { ptr::read_volatile(p) }
                } else {
                    // SAFETY: see above.
                    unsafe { p.read() }
                };
                Color::from_bgr32(raw)
            }
            PixelFormat::Rgb565 => {
                let p = unsafe { self.ptr.add(offset * 2) } as *const u16;
                let raw = if self.volatile {
                    // SAFETY: see above.
                    unsafe { ptr::read_volatile(p) }
                } else {
                    // SAFETY: see above.
                    unsafe { p.read() }
                };
                Color::from_rgb565(raw)
            }
        }
    }

    /// Set a single pixel. Returns `false` when the coordinate is outside the
    /// framebuffer (nothing is drawn in that case).
    #[inline]
    pub fn set_pixel(&mut self, x: i32, y: i32, color: Color) -> bool {
        let Some(offset) = self.pixel_offset(x, y) else {
            return false;
        };
        // SAFETY: `offset` came from the bounds-checked pixel_offset().
        unsafe { self.write_at(offset, color) };
        true
    }

    /// Read a single pixel, or `None` when the coordinate is outside.
    #[inline]
    pub fn get_pixel(&self, x: i32, y: i32) -> Option<Color> {
        let offset = self.pixel_offset(x, y)?;
        // SAFETY: `offset` came from the bounds-checked pixel_offset().
        Some(unsafe { self.read_at(offset) })
    }

    /// Fill the whole framebuffer with `color`.
    pub fn clear(&mut self, color: Color) {
        self.fill_rect(0, 0, self.width as i32, self.height as i32, color);
    }

    /// Fill an axis-aligned rectangle, clipped to the framebuffer.
    ///
    /// Negative `w`/`h` and rectangles completely outside the viewport are
    /// ignored.
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = (x as i64).max(0);
        let y0 = (y as i64).max(0);
        let x1 = (x as i64 + w as i64).min(self.width as i64);
        let y1 = (y as i64 + h as i64).min(self.height as i64);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let (x0, x1) = (x0 as usize, x1 as usize);
        let (y0, y1) = (y0 as usize, y1 as usize);
        let stride = self.stride_px;
        let width = x1 - x0;
        match self.format {
            PixelFormat::Rgb32 | PixelFormat::Bgr32 => {
                let value = if self.format == PixelFormat::Rgb32 {
                    color.to_rgb32()
                } else {
                    color.to_bgr32()
                };
                for row in y0..y1 {
                    // SAFETY: `new` validated the whole range; row/x are inside.
                    let base = unsafe { self.ptr.add(row * stride * 4) } as *mut u32;
                    if self.volatile {
                        for col in x0..x1 {
                            // SAFETY: col < width <= stride, so this is in range.
                            unsafe { ptr::write_volatile(base.add(col), value) };
                        }
                    } else {
                        // SAFETY: ordinary RAM, `x0..x1` lies inside the row
                        // (`x1 <= width <= stride`) and the view borrows the
                        // buffer exclusively. One slice fill replaces the
                        // per-pixel stores.
                        let run =
                            unsafe { core::slice::from_raw_parts_mut(base.add(x0), width) };
                        run.fill(value);
                    }
                }
            }
            PixelFormat::Rgb565 => {
                let value = color.to_rgb565();
                for row in y0..y1 {
                    // SAFETY: `new` validated the whole range; row/x are inside.
                    let base = unsafe { self.ptr.add(row * stride * 2) } as *mut u16;
                    if self.volatile {
                        for col in x0..x1 {
                            // SAFETY: col < width <= stride, as above.
                            unsafe { ptr::write_volatile(base.add(col), value) };
                        }
                    } else {
                        // SAFETY: as above, with the 2-byte pixel size.
                        let run =
                            unsafe { core::slice::from_raw_parts_mut(base.add(x0), width) };
                        run.fill(value);
                    }
                }
            }
        }
    }

    /// Plot one pixel given in `i64` coordinates (internal convenience).
    #[inline]
    fn plot_i64(&mut self, x: i64, y: i64, color: Color) {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return;
        }
        let offset = y as usize * self.stride_px + x as usize;
        // SAFETY: x/y are bounds checked above.
        unsafe { self.write_at(offset, color) };
    }

    /// Draw a 1-pixel Bresenham line, clipped to the framebuffer.
    ///
    /// Handles arbitrarily large coordinates (including `i32::MIN/MAX`)
    /// without overflow: the segment is first clipped exactly (Liang-Barsky)
    /// and only then rasterised.
    pub fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Color) {
        let Some((x0, y0, x1, y1)) = self.clip_line(x0, y0, x1, y1) else {
            return;
        };
        self.bresenham(x0, y0, x1, y1, color);
    }

    /// Rasterise an already clipped integer segment.
    fn bresenham(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Color) {
        let dx = (x1 as i64 - x0 as i64).abs();
        let dy = -(y1 as i64 - y0 as i64).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut x = x0;
        let mut y = y0;
        loop {
            let _ = self.set_pixel(x, y, color);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// Clip a segment to the viewport. Returns integer endpoints inside the
    /// framebuffer, or `None` if the segment is completely outside.
    fn clip_line(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<(i32, i32, i32, i32)> {
        let xmin = 0i64;
        let ymin = 0i64;
        let xmax = self.width as i64 - 1;
        let ymax = self.height as i64 - 1;
        let (x0, y0, x1, y1) = (x0 as i64, y0 as i64, x1 as i64, y1 as i64);
        let dx = x1 - x0;
        let dy = y1 - y0;

        // Parametric t in [0, 1], stored as an exact fraction num/den (den > 0).
        let mut t0 = (0i128, 1i128);
        let mut t1 = (1i128, 1i128);

        let accept = |p: i64, q: i64, t0: &mut (i128, i128), t1: &mut (i128, i128)| -> bool {
            if p == 0 {
                return q >= 0;
            }
            if p < 0 {
                // lower bound: t >= q/p, with a positive denominator
                let candidate = (-(q as i128), -(p as i128));
                if frac_cmp(candidate, *t0) == core::cmp::Ordering::Greater {
                    *t0 = candidate;
                }
            } else {
                // upper bound: t <= q/p
                let candidate = (q as i128, p as i128);
                if frac_cmp(candidate, *t1) == core::cmp::Ordering::Less {
                    *t1 = candidate;
                }
            }
            frac_cmp(*t0, *t1) != core::cmp::Ordering::Greater
        };

        if !accept(-dx, x0 - xmin, &mut t0, &mut t1)
            || !accept(dx, xmax - x0, &mut t0, &mut t1)
            || !accept(-dy, y0 - ymin, &mut t0, &mut t1)
            || !accept(dy, ymax - y0, &mut t0, &mut t1)
        {
            return None;
        }

        let nx0 = interp_clamped(x0, dx, t0, xmin, xmax);
        let ny0 = interp_clamped(y0, dy, t0, ymin, ymax);
        let nx1 = interp_clamped(x0, dx, t1, xmin, xmax);
        let ny1 = interp_clamped(y0, dy, t1, ymin, ymax);
        Some((nx0 as i32, ny0 as i32, nx1 as i32, ny1 as i32))
    }

    /// Draw an unfilled circle outline using the midpoint algorithm.
    ///
    /// The circle is clipped to the framebuffer; negative radii draw nothing.
    pub fn draw_circle(&mut self, cx: i32, cy: i32, radius: i32, color: Color) {
        if radius < 0 {
            return;
        }
        let (cx, cy) = (cx as i64, cy as i64);
        let mut x = radius as i64;
        let mut y = 0i64;
        let mut err = 1 - x;
        while x >= y {
            for &(dx, dy) in &[
                (x, y),
                (y, x),
                (-x, y),
                (-y, x),
                (x, -y),
                (y, -x),
                (-x, -y),
                (-y, -x),
            ] {
                self.plot_i64(cx + dx, cy + dy, color);
            }
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }
    }

    /// Copy a rect of raw pixels from `data` into the framebuffer, clipping at
    /// every edge.
    ///
    /// `src_format` describes the pixels in `data`; the destination pixel
    /// format may differ (conversion is automatic). Returns `false` when the
    /// data slice is too short or empty; clipping is not an error.
    pub fn blit(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_w: usize,
        src_h: usize,
        data: &[u8],
        src_format: PixelFormat,
    ) -> bool {
        let bpp = src_format.bytes_per_pixel();
        let Some(total) = src_w.checked_mul(src_h).and_then(|n| n.checked_mul(bpp)) else {
            return false;
        };
        if src_w == 0 || src_h == 0 || data.len() < total {
            return false;
        }
        let Some((x0, y0, x1, y1)) = self.clip_rect(dst_x, dst_y, src_w, src_h) else {
            return true;
        };
        for sy in y0..y1 {
            for sx in x0..x1 {
                let index = (sy * src_w + sx) * bpp;
                let color = match src_format {
                    PixelFormat::Rgb32 => {
                        let Some(bytes) = data.get(index..index + 4) else {
                            continue;
                        };
                        Color::from_rgb32(u32::from_le_bytes([
                            bytes[0], bytes[1], bytes[2], bytes[3],
                        ]))
                    }
                    PixelFormat::Bgr32 => {
                        let Some(bytes) = data.get(index..index + 4) else {
                            continue;
                        };
                        Color::from_bgr32(u32::from_le_bytes([
                            bytes[0], bytes[1], bytes[2], bytes[3],
                        ]))
                    }
                    PixelFormat::Rgb565 => {
                        let Some(bytes) = data.get(index..index + 2) else {
                            continue;
                        };
                        Color::from_rgb565(u16::from_le_bytes([bytes[0], bytes[1]]))
                    }
                };
                let _ = self.set_pixel(dst_x + sx as i32, dst_y + sy as i32, color);
            }
        }
        true
    }

    /// Copy a rect of `0x00RRGGBB` pixels into the framebuffer, clipping at
    /// every edge.
    ///
    /// This is the fast path for cached images such as a scaled desktop
    /// wallpaper: on an `Rgb32` target the rows are copied with one 32-bit
    /// volatile write per pixel, on `Bgr32`/`Rgb565` the colours are
    /// converted. `data` must hold two-dimensional rows with exactly `src_w`
    /// pixels each; use [`Self::blit_rgb32_strided`] for padded source rows.
    /// Returns `false` when `data` is shorter than `src_w * src_h`.
    pub fn blit_rgb32(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_w: usize,
        src_h: usize,
        data: &[u32],
    ) -> bool {
        self.blit_rgb32_strided(dst_x, dst_y, src_w, src_h, src_w, data)
    }

    /// Like [`Self::blit_rgb32`], with a source row stride of `src_stride`
    /// pixels (>= `src_w`).
    ///
    /// Shared-memory application surfaces use padded rows, so this avoids
    /// copying them into a temporary buffer before blitting. On a RAM `Rgb32`
    /// target every row becomes one `copy_from_slice`; MMIO targets keep the
    /// per-pixel volatile stores.
    ///
    /// Returns `false` when `data` is shorter than `src_stride * src_h`.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_rgb32_strided(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_w: usize,
        src_h: usize,
        src_stride: usize,
        data: &[u32],
    ) -> bool {
        if src_stride < src_w {
            return false;
        }
        let Some(total) = src_stride.checked_mul(src_h) else {
            return false;
        };
        if src_w == 0 || src_h == 0 || data.len() < total {
            return false;
        }
        let Some((x0, y0, x1, y1)) = self.clip_rect(dst_x, dst_y, src_w, src_h) else {
            return true;
        };
        let dst_x = dst_x as i64;
        let dst_y = dst_y as i64;
        let count = x1 - x0;
        // First destination column of the clipped run (`x0` compensates a
        // negative `dst_x`, so this is always >= 0).
        let start_col = (dst_x + x0 as i64) as usize;
        match self.format {
            PixelFormat::Rgb32 | PixelFormat::Bgr32 => {
                let bgr = self.format == PixelFormat::Bgr32;
                for sy in y0..y1 {
                    let row = (dst_y + sy as i64) as usize;
                    // SAFETY: `new` validated the whole surface; row/col are
                    // clipped to `width`/`height` and `stride_px >= width`.
                    let base = unsafe { self.ptr.add(row * self.stride_px * 4) } as *mut u32;
                    let source = &data[sy * src_stride..(sy + 1) * src_stride];
                    if self.volatile {
                        for (sx, &pixel) in source.iter().enumerate().skip(x0).take(count) {
                            let value = if bgr {
                                Color::from_rgb32(pixel).to_bgr32()
                            } else {
                                pixel
                            };
                            let col = (dst_x + sx as i64) as usize;
                            // SAFETY: col < width <= stride, as above.
                            unsafe { ptr::write_volatile(base.add(col), value) };
                        }
                    } else if bgr {
                        for (offset, &pixel) in
                            source[x0..x1].iter().enumerate()
                        {
                            // SAFETY: `start_col + offset < width <= stride`.
                            unsafe {
                                base.add(start_col + offset)
                                    .write(Color::from_rgb32(pixel).to_bgr32())
                            };
                        }
                    } else {
                        // SAFETY: `start_col..start_col + count` lies inside
                        // this row; both slices have exactly `count` elements
                        // and the framebuffer borrows the RAM exclusively.
                        let dst = unsafe {
                            core::slice::from_raw_parts_mut(base.add(start_col), count)
                        };
                        dst.copy_from_slice(&source[x0..x1]);
                    }
                }
            }
            PixelFormat::Rgb565 => {
                for sy in y0..y1 {
                    let row = (dst_y + sy as i64) as usize;
                    // SAFETY: as above, with the 2-byte pixel size.
                    let base = unsafe { self.ptr.add(row * self.stride_px * 2) } as *mut u16;
                    let source = &data[sy * src_stride..(sy + 1) * src_stride];
                    if self.volatile {
                        for (sx, &pixel) in source.iter().enumerate().skip(x0).take(count) {
                            let value = Color::from_rgb32(pixel).to_rgb565();
                            let col = (dst_x + sx as i64) as usize;
                            // SAFETY: col < width <= stride, as above.
                            unsafe { ptr::write_volatile(base.add(col), value) };
                        }
                    } else {
                        for (offset, &pixel) in source[x0..x1].iter().enumerate() {
                            // SAFETY: `start_col + offset < width <= stride`.
                            unsafe {
                                base.add(start_col + offset)
                                    .write(Color::from_rgb32(pixel).to_rgb565())
                            };
                        }
                    }
                }
            }
        }
        true
    }


    /// Draw an RGB565 or RGBA8888 bitmap at `(x, y)`.
    ///
    /// RGBA pixels are alpha-blended over the existing framebuffer content;
    /// fully transparent pixels are skipped and fully opaque pixels are copied
    /// directly. Returns `false` if the data slice is too short for
    /// `w * h` source pixels.
    pub fn draw_bitmap(
        &mut self,
        x: i32,
        y: i32,
        w: usize,
        h: usize,
        data: &[u8],
        format: BitmapFormat,
    ) -> bool {
        let bpp = format.bytes_per_pixel();
        let Some(total) = w.checked_mul(h).and_then(|n| n.checked_mul(bpp)) else {
            return false;
        };
        if w == 0 || h == 0 || data.len() < total {
            return false;
        }
        let Some((x0, y0, x1, y1)) = self.clip_rect(x, y, w, h) else {
            return true;
        };
        for sy in y0..y1 {
            for sx in x0..x1 {
                let index = (sy * w + sx) * bpp;
                let color = match format {
                    BitmapFormat::Rgb565 => {
                        let Some(bytes) = data.get(index..index + 2) else {
                            continue;
                        };
                        Color::from_rgb565(u16::from_le_bytes([bytes[0], bytes[1]]))
                    }
                    BitmapFormat::Rgba8888 => {
                        let Some(bytes) = data.get(index..index + 4) else {
                            continue;
                        };
                        let src = Color::rgba(bytes[0], bytes[1], bytes[2], bytes[3]);
                        if src.a == 0 {
                            continue;
                        }
                        if src.a == 0xff {
                            src
                        } else {
                            let dst_x = x + sx as i32;
                            let dst_y = y + sy as i32;
                            match self.get_pixel(dst_x, dst_y) {
                                Some(bg) => src.blend_over(bg),
                                None => continue,
                            }
                        }
                    }
                };
                let _ = self.set_pixel(x + sx as i32, y + sy as i32, color);
            }
        }
        true
    }

    /// Clip a destination rectangle and return the source-space sub-rect
    /// `(x0, y0, x1, y1)` (exclusive end).
    fn clip_rect(
        &self,
        dst_x: i32,
        dst_y: i32,
        src_w: usize,
        src_h: usize,
    ) -> Option<(usize, usize, usize, usize)> {
        let x0 = (-(dst_x as i64)).max(0);
        let y0 = (-(dst_y as i64)).max(0);
        let x1 = (self.width as i64 - dst_x as i64).min(src_w as i64);
        let y1 = (self.height as i64 - dst_y as i64).min(src_h as i64);
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        Some((x0 as usize, y0 as usize, x1 as usize, y1 as usize))
    }

    /// Draw one character at the default scale (1) with a transparent
    /// background. Returns the horizontal advance (8 pixels).
    pub fn draw_char(&mut self, x: i32, y: i32, ch: u8, fg: Color) -> i32 {
        self.draw_char_scaled(x, y, ch, fg, 1, None)
    }

    /// Draw one character with an integer scale factor and optional background.
    ///
    /// `scale` is clamped to `1..=32`. Returns the horizontal advance in
    /// pixels (`8 * scale`). Characters outside printable ASCII render as `?`.
    pub fn draw_char_scaled(
        &mut self,
        x: i32,
        y: i32,
        ch: u8,
        fg: Color,
        scale: i32,
        bg: Option<Color>,
    ) -> i32 {
        let scale = scale.clamp(1, MAX_SCALE);
        let glyph = font::glyph(ch);
        if let Some(bg) = bg {
            self.fill_rect(x, y, GLYPH_WIDTH * scale, GLYPH_HEIGHT * scale, bg);
        }
        for (row, &bits) in glyph.iter().enumerate() {
            if bits == 0 {
                continue;
            }
            for col in 0..font::FONT_WIDTH {
                if bits & (0x80 >> col) == 0 {
                    continue;
                }
                let px = x + (col as i32) * scale;
                let py = y + (row as i32) * scale;
                self.fill_rect(px, py, scale, scale, fg);
            }
        }
        GLYPH_WIDTH * scale
    }

    /// Draw an ASCII string at scale 1 with a transparent background.
    ///
    /// `\n` starts a new line (back at the initial x). Returns the x position
    /// just after the last rendered glyph.
    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, fg: Color) -> i32 {
        self.draw_text_scaled(x, y, text, fg, 1, None)
    }

    /// Draw an ASCII string with an integer scale factor and optional
    /// background. See [`Self::draw_text`].
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_scaled(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        fg: Color,
        scale: i32,
        bg: Option<Color>,
    ) -> i32 {
        let scale = scale.clamp(1, MAX_SCALE);
        let line_height = GLYPH_HEIGHT * scale;
        let mut cx = x;
        let mut cy = y;
        for &byte in text.as_bytes() {
            if byte == b'\n' {
                cx = x;
                cy = cy.saturating_add(line_height);
                continue;
            }
            cx = cx.saturating_add(self.draw_char_scaled(cx, cy, byte, fg, scale, bg));
        }
        cx
    }

    /// Width in pixels of the widest line of `text` when drawn with `scale`.
    pub fn text_width(text: &str, scale: i32) -> i32 {
        let scale = scale.clamp(1, MAX_SCALE) as i64;
        let longest = text
            .split('\n')
            .map(|line| line.as_bytes().len() as i64)
            .max()
            .unwrap_or(0);
        (longest * GLYPH_WIDTH as i64 * scale).min(i32::MAX as i64) as i32
    }

    /// Scroll the framebuffer content up by `pixels` rows and fill the
    /// uncovered bottom rows with `fill`.
    pub fn scroll_up(&mut self, pixels: usize, fill: Color) {
        let pixels = pixels.min(self.height);
        if pixels == 0 {
            return;
        }
        let row_bytes = self.stride_px * self.bytes_per_pixel();
        let copy_rows = self.height - pixels;
        if copy_rows > 0 {
            let bytes = copy_rows * row_bytes;
            if self.volatile {
                // Device memory: a plain `ptr::copy` is not guaranteed to
                // reach the framebuffer. Copy row by row with volatile
                // byte accesses (the direction is upwards, so the overlap is
                // safe).
                for row in 0..copy_rows {
                    for offset in 0..row_bytes {
                        // SAFETY: both offsets are inside the validated range.
                        unsafe {
                            let value = ptr::read_volatile(
                                self.ptr.add((row + pixels) * row_bytes + offset),
                            );
                            ptr::write_volatile(self.ptr.add(row * row_bytes + offset), value);
                        }
                    }
                }
            } else {
                // SAFETY: `new` validated the complete range; source and
                // destination are inside it. `ptr::copy` (memmove) handles the
                // overlap between rows correctly and non-volatile stores let
                // the compiler batch the RAM copy.
                unsafe {
                    ptr::copy(self.ptr.add(pixels * row_bytes), self.ptr, bytes);
                }
            }
        }
        self.fill_rect(0, copy_rows as i32, self.width as i32, pixels as i32, fill);
    }

    /// Scroll up by whole 8x16 text lines.
    pub fn scroll_up_lines(&mut self, lines: usize, fill: Color) {
        self.scroll_up(lines.saturating_mul(font::FONT_HEIGHT), fill);
    }
}

/// Compare two non-negative-denominator fractions.
fn frac_cmp(a: (i128, i128), b: (i128, i128)) -> core::cmp::Ordering {
    // Both denominators are positive, so cross-multiplication preserves order.
    (a.0 * b.1).cmp(&(b.0 * a.1))
}

/// Interpolate `start + delta * t` and round to the nearest integer, then clamp
/// into `[min, max]`.
fn interp_clamped(start: i64, delta: i64, t: (i128, i128), min: i64, max: i64) -> i64 {
    let den = t.1;
    let num = start as i128 * den + delta as i128 * t.0;
    let value = if num >= 0 {
        (num + den / 2) / den
    } else {
        -((-num + den / 2) / den)
    };
    let clamped = value.clamp(min as i128, max as i128);
    clamped as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offscreen framebuffer for host tests.
    struct Canvas {
        #[allow(dead_code)]
        backing: Vec<u32>,
        fb: Framebuffer,
    }

    impl Canvas {
        fn new(width: usize, height: usize) -> Self {
            Self::with_format(width, height, PixelFormat::Rgb32)
        }

        fn with_format(width: usize, height: usize, format: PixelFormat) -> Self {
            Self::with_mode(width, height, format, false)
        }

        /// `volatile = true` models an MMIO surface, `false` a RAM buffer.
        fn with_mode(width: usize, height: usize, format: PixelFormat, volatile: bool) -> Self {
            let mut backing = vec![0u32; width * height];
            let ptr = backing.as_mut_ptr() as *mut u8;
            // SAFETY: the allocation is 4-byte aligned, large enough for
            // `width * height` pixels in every supported format and owned by
            // `backing`, which lives as long as the framebuffer.
            let fb = unsafe {
                if volatile {
                    Framebuffer::new(ptr, width, height, width, format)
                } else {
                    Framebuffer::new_ram(ptr, width, height, width, format)
                }
            }
            .unwrap();
            Self { backing, fb }
        }

        fn count(&self, color: Color) -> usize {
            let mut n = 0;
            for y in 0..self.fb.height() as i32 {
                for x in 0..self.fb.width() as i32 {
                    if self.fb.get_pixel(x, y) == Some(color) {
                        n += 1;
                    }
                }
            }
            n
        }
    }

    fn ppm(fb: &Framebuffer) -> Vec<u8> {
        let mut out = Vec::with_capacity(fb.width() * fb.height() * 3 + 32);
        out.extend_from_slice(format!("P6\n{} {}\n255\n", fb.width(), fb.height()).as_bytes());
        for y in 0..fb.height() as i32 {
            for x in 0..fb.width() as i32 {
                let c = fb.get_pixel(x, y).unwrap_or(Color::BLACK);
                out.push(c.r);
                out.push(c.g);
                out.push(c.b);
            }
        }
        out
    }

    #[test]
    fn framebuffer_rejects_invalid_geometry() {
        let mut mem = vec![0u32; 64];
        let ptr = mem.as_mut_ptr() as *mut u8;
        // SAFETY: pointer is valid but the geometry is intentionally bad.
        unsafe {
            assert!(Framebuffer::new(core::ptr::null_mut(), 4, 4, 4, PixelFormat::Rgb32).is_none());
            assert!(Framebuffer::new(ptr, 0, 4, 4, PixelFormat::Rgb32).is_none());
            assert!(Framebuffer::new(ptr, 4, 0, 4, PixelFormat::Rgb32).is_none());
            assert!(Framebuffer::new(ptr, 8, 8, 4, PixelFormat::Rgb32).is_none());
            assert!(Framebuffer::new(ptr, 8, 8, 8, PixelFormat::Rgb32).is_some());
        }
    }

    #[test]
    fn set_and_get_pixels_all_formats() {
        for format in [PixelFormat::Rgb32, PixelFormat::Bgr32, PixelFormat::Rgb565] {
            let mut canvas = Canvas::with_format(16, 8, format);
            let color = Color::rgb(0x12, 0x34, 0x56);
            assert!(canvas.fb.set_pixel(3, 4, color));
            let got = canvas.fb.get_pixel(3, 4).unwrap();
            if format == PixelFormat::Rgb565 {
                assert_eq!(got, Color::from_rgb565(color.to_rgb565()));
            } else {
                assert_eq!(got, color);
            }
            assert_eq!(canvas.fb.get_pixel(0, 0), Some(Color::BLACK));
            assert!(!canvas.fb.set_pixel(-1, 0, color));
            assert!(!canvas.fb.set_pixel(0, -1, color));
            assert!(!canvas.fb.set_pixel(16, 0, color));
            assert!(!canvas.fb.set_pixel(0, 8, color));
            assert_eq!(canvas.fb.get_pixel(16, 0), None);
            assert_eq!(canvas.fb.get_pixel(0, 8), None);
        }
    }

    #[test]
    fn color_packing_roundtrips() {
        let c = Color::rgb(0x11, 0x22, 0x33);
        assert_eq!(Color::from_rgb32(c.to_rgb32()), c);
        assert_eq!(Color::from_bgr32(c.to_bgr32()), c);
        assert_eq!(Color::from_rgb565(c.to_rgb565()).r, 0x10);
        assert_eq!(Color::hex(0x112233), c);
        assert_eq!(Color::hex(0x000000), Color::BLACK);
        assert_eq!(Color::rgb(10, 20, 30).a, 0xff);
    }

    #[test]
    fn fill_rect_clips_all_edges() {
        let mut canvas = Canvas::new(32, 24);
        canvas.fb.clear(Color::BLACK);

        // Top-left corner: 4x4 visible.
        canvas.fb.fill_rect(-4, -4, 8, 8, Color::RED);
        assert_eq!(canvas.count(Color::RED), 16);
        assert_eq!(canvas.fb.get_pixel(0, 0), Some(Color::RED));
        assert_eq!(canvas.fb.get_pixel(3, 3), Some(Color::RED));
        assert_eq!(canvas.fb.get_pixel(4, 4), Some(Color::BLACK));

        canvas.fb.clear(Color::BLACK);
        // Bottom-right corner: 4x4 visible.
        canvas.fb.fill_rect(28, 20, 8, 8, Color::GREEN);
        assert_eq!(canvas.count(Color::GREEN), 16);
        assert_eq!(canvas.fb.get_pixel(31, 23), Some(Color::GREEN));
        assert_eq!(canvas.fb.get_pixel(27, 19), Some(Color::BLACK));

        canvas.fb.clear(Color::BLACK);
        // Entirely outside: nothing happens.
        canvas.fb.fill_rect(-100, -100, 50, 50, Color::BLUE);
        canvas.fb.fill_rect(100, 0, 10, 10, Color::BLUE);
        canvas.fb.fill_rect(0, -100, 10, 50, Color::BLUE);
        assert_eq!(canvas.count(Color::BLUE), 0);

        // Inverted/empty sizes are ignored.
        canvas.fb.fill_rect(0, 0, -5, 5, Color::WHITE);
        canvas.fb.fill_rect(0, 0, 5, 0, Color::WHITE);
        assert_eq!(canvas.count(Color::WHITE), 0);
    }

    #[test]
    fn lines_are_clipped_and_drawn() {
        let mut canvas = Canvas::new(32, 24);

        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_line(0, 0, 31, 0, Color::WHITE);
        for x in 0..32 {
            assert_eq!(canvas.fb.get_pixel(x, 0), Some(Color::WHITE), "x={x}");
        }

        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_line(5, 0, 5, 23, Color::CYAN);
        for y in 0..24 {
            assert_eq!(canvas.fb.get_pixel(5, y), Some(Color::CYAN), "y={y}");
        }

        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_line(-5, 10, 5, 10, Color::RED);
        for x in 0..=5 {
            assert_eq!(canvas.fb.get_pixel(x, 10), Some(Color::RED), "x={x}");
        }
        for x in 6..32 {
            assert_eq!(canvas.fb.get_pixel(x, 10), Some(Color::BLACK), "x={x}");
        }

        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_line(0, 0, 10, 10, Color::YELLOW);
        for i in 0..=10 {
            assert_eq!(canvas.fb.get_pixel(i, i), Some(Color::YELLOW), "i={i}");
        }

        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_line(-100, -100, -10, -10, Color::MAGENTA);
        canvas.fb.draw_line(40, 40, 100, 100, Color::MAGENTA);
        assert_eq!(canvas.count(Color::MAGENTA), 0);

        // Bottom/right edge clipping.
        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_line(0, 0, 100, 100, Color::WHITE);
        assert_eq!(canvas.fb.get_pixel(23, 23), Some(Color::WHITE));
        canvas.fb.draw_line(31, 0, 31, 100, Color::WHITE);
        assert_eq!(canvas.fb.get_pixel(31, 23), Some(Color::WHITE));

        // Extreme coordinates must not overflow (and clip to the diagonal).
        canvas.fb.clear(Color::BLACK);
        canvas
            .fb
            .draw_line(i32::MIN, i32::MIN, i32::MAX, i32::MAX, Color::GREEN);
        assert!(canvas.count(Color::GREEN) >= 24);
        assert_eq!(canvas.fb.get_pixel(0, 0), Some(Color::GREEN));
    }

    #[test]
    fn circles_draw_outline() {
        let mut canvas = Canvas::new(40, 40);
        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_circle(20, 20, 10, Color::WHITE);
        assert_eq!(canvas.fb.get_pixel(30, 20), Some(Color::WHITE));
        assert_eq!(canvas.fb.get_pixel(10, 20), Some(Color::WHITE));
        assert_eq!(canvas.fb.get_pixel(20, 10), Some(Color::WHITE));
        assert_eq!(canvas.fb.get_pixel(20, 30), Some(Color::WHITE));
        assert_eq!(canvas.fb.get_pixel(20, 20), Some(Color::BLACK));
        // Clipped circle must not panic.
        canvas.fb.draw_circle(0, 0, 5, Color::RED);
        canvas.fb.draw_circle(-5, -5, 3, Color::RED);
        canvas.fb.draw_circle(20, 20, -1, Color::BLUE);
    }

    #[test]
    fn text_uses_embedded_glyphs() {
        let mut canvas = Canvas::new(64, 32);
        canvas.fb.clear(Color::BLACK);

        // Find a known set pixel in 'A' and verify draw_char puts it there.
        let glyph = font::glyph(b'A');
        let (row, col) = (0..font::FONT_HEIGHT)
            .find_map(|r| {
                (0..font::FONT_WIDTH)
                    .find(|&c| glyph[r] & (0x80 >> c) != 0)
                    .map(|c| (r, c))
            })
            .expect("'A' must have at least one set pixel");
        let advance = canvas.fb.draw_char(5, 7, b'A', Color::WHITE);
        assert_eq!(advance, 8);
        assert_eq!(
            canvas.fb.get_pixel(5 + col as i32, 7 + row as i32),
            Some(Color::WHITE)
        );

        // A zero bit inside the glyph cell stays background.
        let (zero_row, zero_col) = (0..font::FONT_HEIGHT)
            .find_map(|r| {
                (0..font::FONT_WIDTH)
                    .find(|&c| glyph[r] & (0x80 >> c) == 0)
                    .map(|c| (r, c))
            })
            .expect("'A' must have at least one clear pixel");
        assert_eq!(
            canvas
                .fb
                .get_pixel(5 + zero_col as i32, 7 + zero_row as i32),
            Some(Color::BLACK)
        );

        canvas.fb.clear(Color::BLACK);
        let end = canvas.fb.draw_text(0, 0, "AB", Color::WHITE);
        assert_eq!(end, 16);
        assert_eq!(Framebuffer::text_width("AB", 1), 16);
        assert_eq!(Framebuffer::text_width("AB\nABCD", 2), 64);

        // Scaled text: 3x scale fills 3x3 blocks.
        canvas.fb.clear(Color::BLACK);
        canvas
            .fb
            .draw_char_scaled(0, 0, b'A', Color::WHITE, 3, None);
        let first = (5 + col, 7 + row);
        let _ = first;
        let gx = col as i32 * 3;
        let gy = row as i32 * 3;
        for dy in 0..3 {
            for dx in 0..3 {
                assert_eq!(canvas.fb.get_pixel(gx + dx, gy + dy), Some(Color::WHITE));
            }
        }

        // Multi-line text advances by one glyph height.
        canvas.fb.clear(Color::BLACK);
        canvas.fb.draw_text(0, 0, "A\nB", Color::WHITE);
        let b_first = (0..font::FONT_HEIGHT)
            .find_map(|r| {
                (0..font::FONT_WIDTH)
                    .find(|&c| font::glyph(b'B')[r] & (0x80 >> c) != 0)
                    .map(|c| (r, c))
            })
            .unwrap();
        assert_eq!(
            canvas.fb.get_pixel(b_first.1 as i32, 16 + b_first.0 as i32),
            Some(Color::WHITE)
        );

        // Background fill is applied to the whole cell.
        canvas.fb.clear(Color::BLACK);
        canvas
            .fb
            .draw_char_scaled(0, 0, b' ', Color::WHITE, 2, Some(Color::BLUE));
        assert_eq!(canvas.fb.get_pixel(0, 0), Some(Color::BLUE));
        assert_eq!(canvas.fb.get_pixel(15, 31), Some(Color::BLUE));
    }

    #[test]
    fn blit_and_bitmap_with_clipping() {
        let mut canvas = Canvas::new(16, 16);
        canvas.fb.clear(Color::BLACK);

        // 2x2 RGB565: red, green / blue, white.
        let mut rgb565 = Vec::new();
        for value in [0xF800u16, 0x07E0, 0x001F, 0xFFFF] {
            rgb565.extend_from_slice(&value.to_le_bytes());
        }
        assert!(canvas.fb.blit(1, 1, 2, 2, &rgb565, PixelFormat::Rgb565));
        assert_eq!(canvas.fb.get_pixel(1, 1), Some(Color::RED));
        assert_eq!(canvas.fb.get_pixel(2, 1), Some(Color::GREEN));
        assert_eq!(canvas.fb.get_pixel(1, 2), Some(Color::BLUE));
        assert_eq!(canvas.fb.get_pixel(2, 2), Some(Color::WHITE));

        // Negative destination: only the bottom-right source pixel lands at 0,0.
        canvas.fb.clear(Color::BLACK);
        assert!(canvas.fb.blit(-1, -1, 2, 2, &rgb565, PixelFormat::Rgb565));
        assert_eq!(canvas.fb.get_pixel(0, 0), Some(Color::WHITE));
        assert_eq!(canvas.count(Color::WHITE), 1);

        // Too short data is rejected and draws nothing.
        canvas.fb.clear(Color::BLACK);
        assert!(!canvas
            .fb
            .blit(0, 0, 2, 2, &rgb565[..4], PixelFormat::Rgb565));
        assert_eq!(canvas.count(Color::BLACK), 16 * 16);

        // RGBA bitmap with alpha blending over red.
        canvas.fb.clear(Color::RED);
        let rgba = [0x00u8, 0x00, 0xFF, 0x80, 0x00, 0x00, 0xFF, 0x00];
        assert!(canvas
            .fb
            .draw_bitmap(4, 4, 2, 1, &rgba, BitmapFormat::Rgba8888));
        let blended = Color::rgba(0, 0, 255, 0x80).blend_over(Color::RED);
        assert_eq!(canvas.fb.get_pixel(4, 4), Some(blended));
        // Fully transparent source leaves the background untouched.
        assert_eq!(canvas.fb.get_pixel(5, 4), Some(Color::RED));

        // RGB565 bitmap at the edge clips.
        canvas.fb.clear(Color::BLACK);
        assert!(canvas
            .fb
            .draw_bitmap(15, 15, 2, 2, &rgb565, BitmapFormat::Rgb565));
        assert_eq!(canvas.fb.get_pixel(15, 15), Some(Color::RED));
    }

    #[test]
    fn scroll_up_moves_rows_and_fills_bottom() {
        let mut canvas = Canvas::new(16, 8);
        let mut colors = Vec::new();
        for y in 0..8 {
            let color = Color::rgb(y as u8 * 10, 0, 0);
            colors.push(color);
            canvas.fb.fill_rect(0, y, 16, 1, color);
        }
        canvas.fb.scroll_up(3, Color::BLUE);
        for y in 0..5 {
            assert_eq!(
                canvas.fb.get_pixel(0, y),
                Some(colors[(y + 3) as usize]),
                "y={y}"
            );
        }
        for y in 5..8 {
            assert_eq!(canvas.fb.get_pixel(0, y), Some(Color::BLUE), "y={y}");
        }
        // Over-scrolling is clamped to the height.
        canvas.fb.scroll_up(100, Color::BLACK);
        assert_eq!(canvas.count(Color::BLACK), 16 * 8);
    }

    #[test]
    fn scroll_up_lines_uses_16px_lines() {
        let mut canvas = Canvas::new(8, 48);
        canvas.fb.clear(Color::RED);
        canvas.fb.fill_rect(0, 0, 8, 16, Color::GREEN);
        canvas.fb.scroll_up_lines(1, Color::BLUE);
        assert_eq!(canvas.fb.get_pixel(0, 0), Some(Color::RED));
        assert_eq!(canvas.fb.get_pixel(0, 31), Some(Color::RED));
        assert_eq!(canvas.fb.get_pixel(0, 32), Some(Color::BLUE));
    }

    /// Run the same mixed drawing workload through one framebuffer view.
    fn exercise_all_paths(fb: &mut Framebuffer) {
        fb.clear(Color::hex(0x102030));
        fb.fill_rect(-3, 2, 20, 7, Color::RED);
        fb.fill_rect(35, 28, 20, 20, Color::GREEN);
        assert!(fb.set_pixel(1, 1, Color::BLUE));
        fb.draw_line(0, 0, 39, 31, Color::YELLOW);
        fb.draw_circle(20, 16, 9, Color::CYAN);
        fb.draw_text(2, 3, "Hi!", Color::WHITE);
        let rgb565: Vec<u8> = [0xF800u16, 0x07E0, 0x001F, 0xFFFF]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        assert!(fb.blit(4, 5, 2, 2, &rgb565, PixelFormat::Rgb565));
        let pixels = [0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff, 0x00ff_ffff, 0x0012_3456, 0x0065_4321];
        assert!(fb.blit_rgb32(6, 7, 3, 2, &pixels));
        fb.scroll_up(2, Color::MAGENTA);
    }

    #[test]
    fn ram_and_volatile_paths_draw_identically() {
        for format in [PixelFormat::Rgb32, PixelFormat::Bgr32, PixelFormat::Rgb565] {
            let mut ram = Canvas::with_mode(40, 32, format, false);
            let mut mmio = Canvas::with_mode(40, 32, format, true);
            assert!(!ram.fb.is_volatile());
            assert!(mmio.fb.is_volatile());

            exercise_all_paths(&mut ram.fb);
            exercise_all_paths(&mut mmio.fb);

            for y in 0..32 {
                for x in 0..40 {
                    assert_eq!(
                        ram.fb.get_pixel(x, y),
                        mmio.fb.get_pixel(x, y),
                        "format={format:?} at ({x},{y})"
                    );
                }
            }
            assert_eq!(ram.backing, mmio.backing, "format={format:?}");
        }
    }

    #[test]
    fn blit_rgb32_strided_uses_source_stride() {
        let mut canvas = Canvas::new(12, 8);
        canvas.fb.clear(Color::BLACK);
        // 3x2 source with 2 padding pixels per row (stride 5).
        let data = [
            0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff, 0x00de_ad00, 0x00de_ad01,
            0x00ff_ffff, 0x0012_3456, 0x0065_4321, 0x00de_ad02, 0x00de_ad03,
        ];
        assert!(canvas.fb.blit_rgb32_strided(2, 1, 3, 2, 5, &data));
        assert_eq!(canvas.fb.get_pixel(2, 1), Some(Color::RED));
        assert_eq!(canvas.fb.get_pixel(3, 1), Some(Color::GREEN));
        assert_eq!(canvas.fb.get_pixel(4, 1), Some(Color::BLUE));
        assert_eq!(canvas.fb.get_pixel(2, 2), Some(Color::WHITE));
        assert_eq!(canvas.fb.get_pixel(3, 2), Some(Color::hex(0x123456)));
        assert_eq!(canvas.fb.get_pixel(4, 2), Some(Color::hex(0x654321)));
        // Padding is never copied, and the neighbouring pixels stay black.
        assert_eq!(canvas.fb.get_pixel(5, 1), Some(Color::BLACK));
        assert_eq!(canvas.fb.get_pixel(1, 1), Some(Color::BLACK));

        // Negative destination clips like the non-strided path.
        canvas.fb.clear(Color::BLACK);
        assert!(canvas.fb.blit_rgb32_strided(-1, 0, 3, 2, 5, &data));
        assert_eq!(canvas.fb.get_pixel(0, 0), Some(Color::GREEN));
        assert_eq!(canvas.fb.get_pixel(1, 1), Some(Color::hex(0x654321)));
        assert_eq!(canvas.count(Color::BLACK), 12 * 8 - 4);

        // Invalid source geometry is rejected.
        assert!(!canvas.fb.blit_rgb32_strided(0, 0, 3, 2, 2, &data));
        assert!(!canvas.fb.blit_rgb32_strided(0, 0, 3, 3, 5, &data));
    }

    #[test]
    fn from_slice_builds_a_ram_view() {
        let mut pixels = vec![0u32; 10 * 4];
        // SAFETY: the vector is 4-byte aligned, has `stride * height` pixels
        // and stays alive until the view is dropped.
        let mut fb = unsafe {
            Framebuffer::from_slice(&mut pixels, 8, 4, 10, PixelFormat::Rgb32)
        }
        .expect("valid geometry");
        assert!(!fb.is_volatile());
        assert_eq!((fb.width(), fb.height(), fb.stride_px()), (8, 4, 10));
        fb.clear(Color::RED);
        fb.set_pixel(3, 2, Color::GREEN);
        assert_eq!(fb.get_pixel(0, 0), Some(Color::RED));
        assert_eq!(fb.get_pixel(3, 2), Some(Color::GREEN));
        // The trailing padding columns stay untouched.
        assert_eq!(fb.get_pixel(9, 0), None);
        drop(fb);

        assert_eq!(pixels[0], Color::RED.to_rgb32());
        assert_eq!(pixels[2 * 10 + 3], Color::GREEN.to_rgb32());
        assert_eq!(pixels[9], 0, "padding column must stay zero");

        // Too short and non-32-bit views are rejected.
        // SAFETY: rejected before any access; the slice is valid.
        assert!(unsafe {
            Framebuffer::from_slice(&mut pixels[..10], 8, 4, 10, PixelFormat::Rgb32)
        }
        .is_none());
        // SAFETY: rejected before any access; the slice is valid.
        assert!(unsafe {
            Framebuffer::from_slice(&mut pixels, 8, 4, 10, PixelFormat::Rgb565)
        }
        .is_none());
    }

    #[test]
    fn writes_ppm_snapshot_to_target() {
        let mut canvas = Canvas::new(320, 200);
        for y in 0..200i32 {
            let c = Color::rgb(8, (y / 2) as u8, 40);
            canvas.fb.fill_rect(0, y, 320, 1, c);
        }
        canvas.fb.fill_rect(10, 10, 300, 60, Color::hex(0x101820));
        canvas
            .fb
            .draw_text(20, 24, "rkos gfx selftest", Color::hex(0x40ff90));
        canvas.fb.draw_circle(270, 140, 30, Color::CYAN);
        canvas.fb.draw_line(20, 90, 180, 180, Color::YELLOW);
        canvas.fb.fill_rect(200, 90, 80, 40, Color::hex(0x3060c0));

        let data = ppm(&canvas.fb);
        let dir = std::path::Path::new("target");
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("gfx-test.ppm");
        std::fs::write(&path, &data).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert!(meta.len() as usize > 320 * 200 * 3);
        assert!(data.starts_with(b"P6\n320 200\n255\n"));

        // Sanity: the snapshot contains more than a single flat colour.
        let mut colors = std::collections::HashSet::new();
        for y in (0..200).step_by(7) {
            for x in (0..320).step_by(11) {
                colors.insert(canvas.fb.get_pixel(x, y).unwrap());
            }
        }
        assert!(colors.len() > 8, "expected a colourful snapshot");
    }
}
