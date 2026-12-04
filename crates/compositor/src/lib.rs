//! `rkos-compositor` - double buffering with row-diff dirty rectangles for
//! the rkos desktop.
//!
//! The desktop environment always paints a complete frame into a
//! [`Framebuffer`] view. Rendering that frame straight into the QEMU `ramfb`
//! buffer means QEMU/VNC can sample a half-painted screen, and every mouse
//! event causes a full 3 MiB cache flush - the visible flicker.
//!
//! This crate breaks that coupling:
//!
//! * [`Compositor::with_framebuffer`] hands the DE a scoped view onto a
//!   private backbuffer (normal, cached RAM).
//! * [`Compositor::present`] compares that backbuffer row by row against the
//!   real framebuffer and copies only the changed pixel spans. QEMU no longer
//!   sees the desktop being cleared and repainted as a whole, so the visible
//!   churn shrinks to the small dirty region and flicker/tearing are greatly
//!   reduced. This is **not** an atomic page flip: a sample taken in the
//!   middle of the span copies can still show a partially updated dirty
//!   region.
//! * [`Compositor::take_dirty`] returns the bounding rectangle of everything
//!   that was copied, so the caller can clean the CPU data cache for that
//!   region instead of the whole screen.
//!
//! The diff compares against a RAM shadow of the last presented frame, not
//! against the real framebuffer: on hardware the destination is an uncached
//! device mapping, and reading 3 MiB of it every frame dominated the desktop
//! frame time. The shadow costs one extra framebuffer (3 MiB at 1024x768) and
//! is updated in the same pass as the real surface.
//!
//! # Example
//!
//! ```
//! use rkos_compositor::Compositor;
//! use rkos_gfx::{Color, Framebuffer, PixelFormat};
//!
//! let mut backing = vec![0u32; 64 * 64];
//! let mut real = unsafe {
//!     Framebuffer::new_ram(backing.as_mut_ptr() as *mut u8, 64, 64, 64, PixelFormat::Rgb32)
//! }
//! .unwrap();
//!
//! let mut compositor = Compositor::new(64, 64).unwrap();
//! compositor.with_framebuffer(|fb| fb.clear(Color::hex(0x112233)));
//! compositor.present_full(&mut real);
//!
//! // Only a 4x4 rectangle changes on the next frame.
//! compositor.with_framebuffer(|fb| fb.fill_rect(10, 10, 4, 4, Color::WHITE));
//! let dirty = compositor.present(&mut real);
//! assert_eq!(dirty, rkos_compositor::Rect::new(10, 10, 4, 4));
//! ```
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_op_in_unsafe_fn)]

extern crate alloc;

use alloc::vec::Vec;
use core::ptr;

use rkos_gfx::shader::PostShader;
use rkos_gfx::{Framebuffer, PixelFormat};

/// Bytes per pixel of the compositor backbuffer (`XRGB8888`).
pub const BYTES_PER_PIXEL: usize = 4;

/// Unchanged pixels up to this gap between two changed spans are copied along
/// with the surrounding spans.
///
/// Keeping the gap small (a few pixels) avoids a separate copy call for tiny
/// speckles while never widening a dirty rectangle noticeably.
const MERGE_GAP: usize = 4;

/// Axis-aligned rectangle in screen pixels.
///
/// `w`/`h` may be zero or negative to represent an empty rectangle, which is
/// what [`Rect::empty`] does. Coordinates are signed because the DE's own
/// `rkos-de`-style layout code works with `i32` (clipping, negatives).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    /// Left edge in pixels.
    pub x: i32,
    /// Top edge in pixels.
    pub y: i32,
    /// Width in pixels (empty when `<= 0`).
    pub w: i32,
    /// Height in pixels (empty when `<= 0`).
    pub h: i32,
}

impl Rect {
    /// Create a rectangle. No validation is done; empty sizes are allowed.
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    /// The empty rectangle at the origin.
    pub const fn empty() -> Self {
        Self::new(0, 0, 0, 0)
    }

    /// Whether the rectangle covers no pixels.
    pub const fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// Right edge (exclusive).
    pub const fn right(&self) -> i32 {
        self.x.saturating_add(self.w)
    }

    /// Bottom edge (exclusive).
    pub const fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h)
    }

    /// Number of pixels covered (`0` when empty).
    pub fn area(&self) -> usize {
        if self.is_empty() {
            0
        } else {
            (self.w as usize) * (self.h as usize)
        }
    }

    /// Whether `(px, py)` lies inside the rectangle.
    pub fn contains(&self, px: i32, py: i32) -> bool {
        !self.is_empty() && px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }

    /// Smallest rectangle covering both `self` and `other`.
    pub fn union(self, other: Rect) -> Rect {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Rect::new(x, y, right - x, bottom - y)
    }

    /// Overlap of both rectangles (`Rect::empty` if they do not intersect).
    pub fn intersection(self, other: Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= x || bottom <= y {
            Rect::empty()
        } else {
            Rect::new(x, y, right - x, bottom - y)
        }
    }
}

/// A rectangle of opaque client pixels that is presented straight to the
/// scanout buffer, bypassing the backbuffer.
///
/// Used by surface clients (shared-memory windows): the WM draws everything
/// else into the backbuffer and hands the window's pixels here. `present*`
/// copies them over the finished frame without ever touching the backbuffer,
/// which removes one read+write of the whole window per frame.
#[derive(Clone, Copy)]
pub struct Overlay<'a> {
    /// Destination left edge in screen pixels (may be negative; clipped).
    pub x: i32,
    /// Destination top edge in screen pixels (may be negative; clipped).
    pub y: i32,
    /// Source width in pixels (the visible part when clipped).
    pub width: usize,
    /// Source height in pixels.
    pub height: usize,
    /// Source row stride in pixels.
    pub stride: usize,
    /// Source pixels (`0x00RRGGBB`).
    pub pixels: &'a [u32],
}

/// Clipped destination/source coordinates of an [`Overlay`].
#[derive(Clone, Copy)]
struct OverlayClip {
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    sx: usize,
    sy: usize,
}

impl<'a> Overlay<'a> {
    fn clip(&self, cols: usize, rows: usize) -> Option<OverlayClip> {
        if self.width == 0 || self.height == 0 || self.stride < self.width {
            return None;
        }
        let total = self.stride.checked_mul(self.height)?;
        if self.pixels.len() < total {
            return None;
        }
        let x0 = self.x.max(0) as usize;
        let y0 = self.y.max(0) as usize;
        let x1 = (self.x as i64 + self.width as i64).min(cols as i64).max(0) as usize;
        let y1 = (self.y as i64 + self.height as i64).min(rows as i64).max(0) as usize;
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        Some(OverlayClip {
            x0,
            x1,
            y0,
            y1,
            sx: (x0 as i64 - self.x as i64) as usize,
            sy: (y0 as i64 - self.y as i64) as usize,
        })
    }

    fn rect(clip: OverlayClip) -> Rect {
        Rect::new(
            clip.x0 as i32,
            clip.y0 as i32,
            (clip.x1 - clip.x0) as i32,
            (clip.y1 - clip.y0) as i32,
        )
    }
}

/// A double-buffered 32-bit `XRGB8888` compositor.
///
/// The backbuffer is stored as a `Vec<u32>`. [`Compositor::present`] diffs it
/// against `shadow`, a RAM copy of what was last written to the real
/// framebuffer, instead of reading the (possibly uncached MMIO) destination
/// back. That keeps the per-frame compare in cached normal memory; copying the
/// changed spans into the real surface remains the only device traffic.
/// [`Compositor::with_framebuffer`] lends a `Framebuffer` view into the
/// backbuffer for the duration of a closure; no view can outlive the
/// compositor or alias a [`Compositor::present`] destination in safe code.
pub struct Compositor {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
    /// RAM copy of the pixels last presented to the real framebuffer.
    ///
    /// Kept in sync by `present*`; it lets the row diff avoid reading the
    /// destination (a device mapping on real hardware, uncached and slow).
    shadow: Vec<u32>,
    /// Bounding rectangle of the last [`Compositor::present`] copy.
    dirty: Rect,
    /// Bytes copied into the real framebuffer since creation.
    bytes_copied: u64,
    /// Bytes copied by the most recent present.
    last_present_bytes: u64,
    /// Number of present calls (full, partial or diff).
    frames: u64,
    /// Whether the shadow is stale inside an overlay (last present used one).
    overlay_active: bool,
    /// Clipped overlay rect of the last present, if any.
    last_overlay_rect: Option<Rect>,
    /// Whole-frame post-processing effect applied before the diff.
    shader: PostShader,
    /// Whether `pixels` already contains the shaded frame.
    shader_applied: bool,
}

impl Compositor {
    /// Allocate a `width` x `height` backbuffer.
    ///
    /// Returns `None` for a zero dimension, an overflow, or when the heap
    /// cannot provide the backing store (the allocation is fallible; it never
    /// aborts).
    pub fn new(width: usize, height: usize) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        // `Framebuffer::new_ram` (used by `with_framebuffer`) rejects dimensions
        // above `i32::MAX`; reject them here so that call cannot fail later.
        if width > i32::MAX as usize || height > i32::MAX as usize {
            return None;
        }
        let len = width.checked_mul(height)?;
        // `Vec<u32>` requires at most `isize::MAX` bytes; check before trying.
        if len.checked_mul(BYTES_PER_PIXEL)? > isize::MAX as usize {
            return None;
        }
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(len).ok()?;
        pixels.resize(len, 0u32);
        let mut shadow = Vec::new();
        shadow.try_reserve_exact(len).ok()?;
        // The shadow starts as "whatever the destination contained". The first
        // `present_full` (which `Desktop::render_present` always does for a new
        // target) overwrites both, so the initial value is irrelevant.
        shadow.resize(len, 0u32);
        Some(Self {
            width,
            height,
            pixels,
            shadow,
            dirty: Rect::empty(),
            bytes_copied: 0,
            last_present_bytes: 0,
            frames: 0,
            overlay_active: false,
            last_overlay_rect: None,
            shader: PostShader::None,
            shader_applied: true,
        })
    }

    /// Backbuffer width in pixels.
    #[inline]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Backbuffer height in pixels.
    #[inline]
    pub const fn height(&self) -> usize {
        self.height
    }

    /// Size of the backbuffer allocation in bytes (`width * height * 4`).
    #[inline]
    pub fn backbuffer_bytes(&self) -> usize {
        self.pixels.len() * BYTES_PER_PIXEL
    }

    /// Run `f` with a drawing surface over the backbuffer.
    ///
    /// The surface points at the private backbuffer and is only valid for the
    /// duration of the call. The closure receives `&mut Framebuffer` rather
    /// than an owned `Framebuffer`: an owned value could be returned from the
    /// closure and stored, which would let safe code keep drawing after the
    /// compositor was dropped (use-after-free) or hand the view to
    /// [`Compositor::present`] as its destination (backbuffer aliasing).
    /// Borrowing the view inside the call closes both holes.
    pub fn with_framebuffer<R>(&mut self, f: impl FnOnce(&mut Framebuffer) -> R) -> Option<R> {
        let ptr = self.pixels.as_mut_ptr().cast::<u8>();
        // SAFETY: `Compositor::new` validated the geometry and `Vec<u32>`
        // provides `width * height` aligned, writable pixels that stay alive
        // for the whole call. The `&mut self` borrow also prevents any other
        // compositor method from touching the backbuffer while `f` runs.
        // `Compositor::new` rejects every geometry this can reject, so this
        // branch means the compositor state itself is damaged (or the
        // backbuffer was resized behind its back). A desktop process must not
        // panic on that: log it and let the caller skip the frame.
        //
        // The backbuffer is ordinary heap RAM, not MMIO: `new_ram` lets the
        // drawing methods use plain (batchable) stores.
        let mut fb = unsafe {
            Framebuffer::new_ram(ptr, self.width, self.height, self.width, PixelFormat::Rgb32)
        }?;
        // The closure paints a fresh frame; the shader is applied once in the
        // next present.
        self.shader_applied = false;
        Some(f(&mut fb))
    }

    /// Read-only access to the raw backbuffer pixels (`0x00RRGGBB`).
    pub fn backbuffer(&self) -> &[u32] {
        &self.pixels
    }

    /// Mutable access to the raw backbuffer pixels (tests, tools).
    ///
    /// Do not call this from inside [`Compositor::with_framebuffer`] or while
    /// its closure still runs.
    pub fn backbuffer_mut(&mut self) -> &mut [u32] {
        self.shader_applied = false;
        &mut self.pixels
    }

    /// Set the post-processing effect applied to every presented frame.
    ///
    /// [`PostShader::None`] disables it (no extra work). Changing the shader
    /// forces the next present to re-apply it to the current backbuffer.
    pub fn set_shader(&mut self, shader: PostShader) {
        if self.shader != shader {
            self.shader = shader;
            self.shader_applied = false;
        }
    }

    /// Current post-processing effect.
    pub const fn shader(&self) -> PostShader {
        self.shader
    }

    /// Apply the shader once per freshly drawn frame, before the diff.
    fn apply_shader(&mut self) {
        if self.shader == PostShader::None || self.shader_applied {
            return;
        }
        self.shader
            .apply(&mut self.pixels, self.width, self.height, self.width);
        self.shader_applied = true;
    }

    /// Present the diff between the backbuffer and `real`.
    ///
    /// Compares every row and copies only changed pixel spans (plus gaps of at
    /// most `MERGE_GAP` pixels). Returns the bounding rectangle of the copy
    /// and records it for [`Compositor::take_dirty`].
    ///
    /// The diff compares against the compositor's RAM shadow of the last
    /// presented frame, not against `real` (reading the device mapping back
    /// would be slow). Call [`Compositor::present_full`] first and whenever the
    /// destination changes.
    ///
    /// The function does not clean any CPU caches; the caller does that for the
    /// returned rectangle (`ramfb::flush_range` in the kernel).
    pub fn present(&mut self, real: &mut Framebuffer) -> Rect {
        if !compatible(real) {
            self.dirty = Rect::empty();
            self.last_present_bytes = 0;
            return self.dirty;
        }
        if self.overlay_active {
            // The shadow is stale where the last frame used an overlay; a
            // full copy re-synchronises it before diffing again.
            return self.present_full(real);
        }
        self.apply_shader();

        let cols = self.width.min(real.width());
        let rows = self.height.min(real.height());
        let front_stride = real.stride_px();
        let back = self.pixels.as_ptr();
        let shadow = self.shadow.as_mut_ptr();
        let front = real.as_mut_ptr().cast::<u32>();

        let mut dirty = Rect::empty();
        let mut copied = 0usize;

        for y in 0..rows {
            // SAFETY: `y < self.height` and `y < real.height()`, so all row
            // pointers are inside their buffers for `cols` pixels.
            let back_row = unsafe { back.add(y * self.width) };
            let shadow_row = unsafe { shadow.add(y * self.width) };
            let front_row = unsafe { front.add(y * front_stride) };
            let (row_copied, row_dirty) =
                unsafe { diff_span(back_row, shadow_row, front_row, y, 0, cols) };
            copied += row_copied;
            dirty = dirty.union(row_dirty);
        }

        self.overlay_active = false;
        self.last_overlay_rect = None;
        self.finish_present(dirty, copied)
    }

    /// Copy the whole backbuffer into `real` and mark the whole surface dirty.
    ///
    /// Use this for the first frame (the real buffer may contain stale pixels
    /// from a previous frontend) and after a mode change.
    pub fn present_full(&mut self, real: &mut Framebuffer) -> Rect {
        if !compatible(real) {
            self.dirty = Rect::empty();
            self.last_present_bytes = 0;
            return self.dirty;
        }

        self.apply_shader();
        let cols = self.width.min(real.width());
        let rows = self.height.min(real.height());
        let front_stride = real.stride_px();
        let back = self.pixels.as_ptr();
        let shadow = self.shadow.as_mut_ptr();
        let front = real.as_mut_ptr().cast::<u32>();

        for y in 0..rows {
            // SAFETY: see `present`; full rows are within all three buffers.
            unsafe {
                let src = back.add(y * self.width);
                let dst = front.add(y * front_stride);
                let shadow_dst = shadow.add(y * self.width);
                ptr::copy_nonoverlapping(src, dst, cols);
                ptr::copy_nonoverlapping(src, shadow_dst, cols);
            }
        }

        self.overlay_active = false;
        self.last_overlay_rect = None;
        let dirty = Rect::new(0, 0, cols as i32, rows as i32);
        self.finish_present(dirty, cols * rows * BYTES_PER_PIXEL)
    }

    /// Copy the whole backbuffer and then `overlay` into `real`.
    ///
    /// This is the resynchronisation frame: it updates the whole RAM shadow and
    /// paints the overlay on top (front only; the shadow does not need the
    /// overlay pixels because later diffs skip that rectangle).
    pub fn present_full_with_overlay(
        &mut self,
        real: &mut Framebuffer,
        overlay: Option<&Overlay<'_>>,
    ) -> Rect {
        if self.shader != PostShader::None {
            return self.present_full(real);
        }
        if !compatible(real) {
            self.dirty = Rect::empty();
            self.last_present_bytes = 0;
            return self.dirty;
        }
        let cols = self.width.min(real.width());
        let rows = self.height.min(real.height());
        let clip = overlay.and_then(|overlay| overlay.clip(cols, rows));
        let Some(clip) = clip else {
            return self.present_full(real);
        };

        let front_stride = real.stride_px();
        let back = self.pixels.as_ptr();
        let shadow = self.shadow.as_mut_ptr();
        let front = real.as_mut_ptr().cast::<u32>();

        for y in 0..rows {
            // SAFETY: full rows are inside all three buffers.
            unsafe {
                let src = back.add(y * self.width);
                let dst = front.add(y * front_stride);
                let shadow_dst = shadow.add(y * self.width);
                ptr::copy_nonoverlapping(src, dst, cols);
                ptr::copy_nonoverlapping(src, shadow_dst, cols);
            }
        }

        let Some(ov) = overlay else {
            return self.present_full(real);
        };
        let overlay_bytes = (clip.x1 - clip.x0) * (clip.y1 - clip.y0) * BYTES_PER_PIXEL;
        for y in clip.y0..clip.y1 {
            let sy = clip.sy + (y - clip.y0);
            // SAFETY: the clip validated source rows/columns; destination row
            // is inside the front buffer.
            unsafe {
                let src = ov.pixels.as_ptr().add(sy * ov.stride + clip.sx);
                let dst = front.add(y * front_stride + clip.x0);
                copy_front(dst, src, clip.x1 - clip.x0);
            }
        }

        let mut dirty = Rect::new(0, 0, cols as i32, rows as i32);
        dirty = dirty.union(Overlay::rect(clip));
        self.overlay_active = true;
        self.last_overlay_rect = Some(Overlay::rect(clip));
        self.finish_present(
            dirty,
            cols * rows * BYTES_PER_PIXEL + overlay_bytes,
        )
    }

    /// Present the diff between the backbuffer and the shadow, but paint
    /// `overlay` on top of the written frame.
    ///
    /// Pixels inside the overlay rectangle are copied from the client buffer to
    /// the front only; they are never written to the shadow, so the compositor
    /// does not pay for a 1 MiB shadow update of an always-changing window. On
    /// the first frame, after a size change or when the overlay disappears this
    /// falls back to [`Compositor::present_full_with_overlay`] to resynchronise
    /// the shadow once.
    pub fn present_with_overlay(
        &mut self,
        real: &mut Framebuffer,
        overlay: Option<&Overlay<'_>>,
    ) -> Rect {
        if self.shader != PostShader::None {
            // The overlay bypasses the backbuffer and would not be shaded;
            // a shader needs the normal diff path over the shaded frame.
            return self.present(real);
        }
        if !compatible(real) {
            self.dirty = Rect::empty();
            self.last_present_bytes = 0;
            return self.dirty;
        }
        let cols = self.width.min(real.width());
        let rows = self.height.min(real.height());
        let clip = overlay.and_then(|overlay| overlay.clip(cols, rows));
        let current = clip.map(Overlay::rect);
        if current.is_none() {
            // No visible overlay: normal diff, resynchronising first when the
            // shadow is stale from a previous overlay frame.
            return if self.overlay_active {
                self.present_full(real)
            } else {
                self.present(real)
            };
        }
        if !self.overlay_active || self.last_overlay_rect != current {
            return self.present_full_with_overlay(real, overlay);
        }
        let Some(clip) = clip else { return self.present_full(real) };
        let Some(ov) = overlay else {
            return self.present_full(real);
        };

        let front_stride = real.stride_px();
        let back = self.pixels.as_ptr();
        let shadow = self.shadow.as_mut_ptr();
        let front = real.as_mut_ptr().cast::<u32>();

        let mut dirty = Rect::empty();
        let mut copied = 0usize;
        for y in 0..rows {
            // SAFETY: `y < rows`, all three row pointers are inside their
            // buffers for `cols` pixels.
            let back_row = unsafe { back.add(y * self.width) };
            let shadow_row = unsafe { shadow.add(y * self.width) };
            let front_row = unsafe { front.add(y * front_stride) };
            if y < clip.y0 || y >= clip.y1 {
                let (row_copied, row_dirty) =
                    unsafe { diff_span(back_row, shadow_row, front_row, y, 0, cols) };
                copied += row_copied;
                dirty = dirty.union(row_dirty);
                continue;
            }
            // Left of the overlay.
            let (left_copied, left_dirty) =
                unsafe { diff_span(back_row, shadow_row, front_row, y, 0, clip.x0) };
            copied += left_copied;
            dirty = dirty.union(left_dirty);
            // The overlay itself: front only.
            let count = clip.x1 - clip.x0;
            let sy = clip.sy + (y - clip.y0);
            unsafe {
                let src = ov.pixels.as_ptr().add(sy * ov.stride + clip.sx);
                let dst = front_row.add(clip.x0);
                copy_front(dst, src, count);
            }
            copied += count * BYTES_PER_PIXEL;
            dirty = dirty.union(Rect::new(clip.x0 as i32, y as i32, count as i32, 1));
            // Right of the overlay.
            let (right_copied, right_dirty) =
                unsafe { diff_span(back_row, shadow_row, front_row, y, clip.x1, cols) };
            copied += right_copied;
            dirty = dirty.union(right_dirty);
        }

        self.finish_present(dirty, copied)
    }

    /// Present only `overlay`, without touching the backbuffer or diffing.
    ///
    /// Used for steady-state animation frames: the desktop behind the overlay
    /// did not change since the last full present, so copying the client rows
    /// to the front is the whole frame. Returns `None` when the compositor is
    /// not in overlay steady state (the caller must do a full render then).
    pub fn present_overlay_only(
        &mut self,
        real: &mut Framebuffer,
        overlay: &Overlay<'_>,
    ) -> Option<Rect> {
        if self.shader != PostShader::None || !compatible(real) {
            return None;
        }
        let cols = self.width.min(real.width());
        let rows = self.height.min(real.height());
        let clip = overlay.clip(cols, rows)?;
        let rect = Overlay::rect(clip);
        if !self.overlay_active || self.last_overlay_rect != Some(rect) {
            return None;
        }

        let front_stride = real.stride_px();
        let front = real.as_mut_ptr().cast::<u32>();
        for y in clip.y0..clip.y1 {
            let sy = clip.sy + (y - clip.y0);
            // SAFETY: the clip validated source rows/columns; the destination
            // row is inside the front buffer.
            unsafe {
                let src = overlay.pixels.as_ptr().add(sy * overlay.stride + clip.sx);
                let dst = front.add(y * front_stride + clip.x0);
                copy_front(dst, src, clip.x1 - clip.x0);
            }
        }
        let bytes = (clip.x1 - clip.x0) * (clip.y1 - clip.y0) * BYTES_PER_PIXEL;
        Some(self.finish_present(rect, bytes))
    }

    /// Copy exactly `rect` (clipped to both buffers) into `real`.
    ///
    /// Unlike [`Compositor::present`] this does not compare pixels; it is meant
    /// for callers that already know the dirty region (for example a cursor
    /// only repaint).
    pub fn present_rect(&mut self, real: &mut Framebuffer, rect: Rect) -> Rect {
        if !compatible(real) {
            self.dirty = Rect::empty();
            self.last_present_bytes = 0;
            return self.dirty;
        }

        // The shader is global, so a rect-only present must also copy the
        // pixels the effect can touch around it.
        self.apply_shader();
        let radius = self.shader.radius() as i32;
        let rect = Rect::new(
            rect.x.saturating_sub(radius),
            rect.y.saturating_sub(radius),
            rect.w.saturating_add(2 * radius),
            rect.h.saturating_add(2 * radius),
        );
        let bounds = Rect::new(
            0,
            0,
            self.width.min(real.width()) as i32,
            self.height.min(real.height()) as i32,
        );
        let clipped = rect.intersection(bounds);
        if clipped.is_empty() {
            self.dirty = Rect::empty();
            self.last_present_bytes = 0;
            return self.dirty;
        }

        let front_stride = real.stride_px();
        let back = self.pixels.as_ptr();
        let shadow = self.shadow.as_mut_ptr();
        let front = real.as_mut_ptr().cast::<u32>();
        let x = clipped.x as usize;
        let width = clipped.w as usize;
        let rows = clipped.h as usize;

        for row in 0..rows {
            let y = clipped.y as usize + row;
            // SAFETY: the clipped rectangle lies inside all three buffers.
            unsafe {
                let src = back.add(y * self.width + x);
                let dst = front.add(y * front_stride + x);
                let shadow_dst = shadow.add(y * self.width + x);
                ptr::copy_nonoverlapping(src, dst, width);
                ptr::copy_nonoverlapping(src, shadow_dst, width);
            }
        }

        let bytes = width * rows * BYTES_PER_PIXEL;
        self.finish_present(clipped, bytes)
    }

    fn finish_present(&mut self, dirty: Rect, bytes: usize) -> Rect {
        self.dirty = dirty;
        self.last_present_bytes = bytes as u64;
        self.bytes_copied = self.bytes_copied.saturating_add(bytes as u64);
        self.frames = self.frames.saturating_add(1);
        dirty
    }

    /// Dirty rectangle of the last present, without clearing it.
    pub const fn dirty_after_last_present(&self) -> Rect {
        self.dirty
    }

    /// Take the dirty rectangle of the last present and reset it to empty.
    ///
    /// This is what the kernel passes to `ramfb::flush_range`; the next present
    /// starts with a clean slate.
    ///
    /// The rectangle is the **bounding box** of all copied spans. When changes
    /// are far apart (for example the old and the new cursor position) it can
    /// cover much more than was actually copied, so the cache clean is correct
    /// but not minimal in that case.
    pub fn take_dirty(&mut self) -> Rect {
        let dirty = self.dirty;
        self.dirty = Rect::empty();
        dirty
    }

    /// Total bytes copied into the real framebuffer since creation.
    pub const fn bytes_copied(&self) -> u64 {
        self.bytes_copied
    }

    /// Read and reset [`Compositor::bytes_copied`] (per-interval measurement).
    pub fn take_bytes_copied(&mut self) -> u64 {
        let bytes = self.bytes_copied;
        self.bytes_copied = 0;
        bytes
    }

    /// Bytes copied by the most recent present.
    pub const fn last_present_bytes(&self) -> u64 {
        self.last_present_bytes
    }

    /// Number of present calls since creation.
    pub const fn frames(&self) -> u64 {
        self.frames
    }
}

/// Copy `count` pixels into the real framebuffer.
///
/// The destination may be an ARM Device mapping (`/dev/fb0`), where only
/// naturally aligned 32-bit accesses are guaranteed to work; do not replace
/// this with wide or vector stores.
///
/// # Safety
///
/// `dst`/`src` must point to `count` valid, 4-byte aligned `u32` values; the
/// ranges must not overlap.
#[inline]
unsafe fn copy_front(dst: *mut u32, src: *const u32, count: usize) {
    let mut i = 0usize;
    while i + 4 <= count {
        // SAFETY: four aligned in-range loads/stores.
        unsafe {
            dst.add(i).write(src.add(i).read());
            dst.add(i + 1).write(src.add(i + 1).read());
            dst.add(i + 2).write(src.add(i + 2).read());
            dst.add(i + 3).write(src.add(i + 3).read());
        }
        i += 4;
    }
    while i < count {
        // SAFETY: `i < count`.
        unsafe { dst.add(i).write(src.add(i).read()) };
        i += 1;
    }
}

/// Copy the changed spans of `start..end` from the backbuffer to the front
/// buffer and the shadow. Returns `(bytes copied, dirty rect)`.
///
/// # Safety
///
/// All three rows must be valid for at least `end` pixels and must not overlap.
#[inline]
unsafe fn diff_span(
    back: *const u32,
    shadow: *mut u32,
    front: *mut u32,
    y: usize,
    start: usize,
    end: usize,
) -> (usize, Rect) {
    let mut copied = 0usize;
    let mut dirty = Rect::empty();
    if start >= end {
        return (copied, dirty);
    }
    let mut x = start;
    while x < end {
        // SAFETY: `x < end`, rows are valid up to `end`.
        if unsafe { *back.add(x) } == unsafe { *shadow.add(x) } {
            x += 1;
            continue;
        }
        let span_start = x;
        let mut last_changed = x;
        let mut probe = x + 1;
        while probe < end && probe - last_changed <= MERGE_GAP {
            // SAFETY: `probe < end`.
            if unsafe { *back.add(probe) } != unsafe { *shadow.add(probe) } {
                last_changed = probe;
            }
            probe += 1;
        }
        let span_end = last_changed + 1;
        let count = span_end - span_start;
        // SAFETY: `span_start + count <= end`; the buffers do not overlap.
        unsafe {
            copy_front(front.add(span_start), back.add(span_start), count);
            ptr::copy_nonoverlapping(back.add(span_start), shadow.add(span_start), count);
        }
        copied += count * BYTES_PER_PIXEL;
        dirty = dirty.union(Rect::new(span_start as i32, y as i32, count as i32, 1));
        x = span_end;
    }
    (copied, dirty)
}

/// The compositor only drives 32-bit `XRGB8888` surfaces, like `ramfb`.
fn compatible(real: &Framebuffer) -> bool {
    real.format() == PixelFormat::Rgb32 && real.bytes_per_pixel() == BYTES_PER_PIXEL
}

/// Fast row comparison: compare two pixels at a time as `u64`.
///
/// Only the first `width` pixels of both rows are inspected.
///
/// # Safety
///
/// `back` and `front` must each point to at least `width` valid `u32` values.
#[inline]
unsafe fn row_differs(back: *const u32, front: *const u32, width: usize) -> bool {
    let mut x = 0;
    while x + 2 <= width {
        // SAFETY: reads two in-row pixels; `x + 2 <= width` keeps them inside.
        let a = unsafe { ptr::read_unaligned(back.add(x).cast::<u64>()) };
        let b = unsafe { ptr::read_unaligned(front.add(x).cast::<u64>()) };
        if a != b {
            return true;
        }
        x += 2;
    }
    while x < width {
        // SAFETY: `x < width`.
        if unsafe { *back.add(x) } != unsafe { *front.add(x) } {
            return true;
        }
        x += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offscreen `XRGB8888` framebuffer backed by a heap vector.
    struct Surface {
        backing: Vec<u32>,
        fb: Framebuffer,
    }

    impl Surface {
        fn new(width: usize, height: usize) -> Self {
            Self::with_stride(width, height, width)
        }

        /// A surface whose rows are padded to `stride` pixels.
        fn with_stride(width: usize, height: usize, stride: usize) -> Self {
            let mut backing = Vec::new();
            backing.resize(stride * height, 0u32);
            let ptr = backing.as_mut_ptr().cast::<u8>();
            // SAFETY: the vector owns `stride * height` aligned pixels and is
            // moved into `Self` without reallocating its heap buffer.
            let fb = unsafe { Framebuffer::new_ram(ptr, width, height, stride, PixelFormat::Rgb32) }
                .expect("valid framebuffer geometry");
            Self { backing, fb }
        }

        fn pixel(&self, x: usize, y: usize) -> u32 {
            self.backing[y * self.fb.stride_px() + x]
        }
    }

    fn fill(compositor: &mut Compositor, color: u32) {
        compositor.backbuffer_mut().fill(color);
    }

    /// Fill the backbuffer, present a full frame and reset the per-frame
    /// counters so the following assertions only cover the frame under test.
    fn screen_fill(compositor: &mut Compositor, real: &mut Framebuffer, color: u32) {
        compositor.with_framebuffer(|fb| fb.clear(rkos_gfx::Color::from_rgb32(color)));
        compositor.present_full(real);
        compositor.take_dirty();
        compositor.take_bytes_copied();
    }

    #[test]
    fn rejects_invalid_geometry() {
        assert!(Compositor::new(0, 10).is_none());
        assert!(Compositor::new(10, 0).is_none());
        assert!(Compositor::new(usize::MAX, 2).is_none());
        assert!(Compositor::new(1024, 768).is_some());
    }

    #[test]
    fn present_full_copies_everything() {
        let mut compositor = Compositor::new(8, 4).unwrap();
        let mut surface = Surface::new(8, 4);
        fill(&mut compositor, 0x0011_2233);

        let dirty = compositor.present_full(&mut surface.fb);

        assert_eq!(dirty, Rect::new(0, 0, 8, 4));
        assert_eq!(compositor.dirty_after_last_present(), Rect::new(0, 0, 8, 4));
        assert_eq!(compositor.bytes_copied(), 8 * 4 * 4);
        assert_eq!(compositor.last_present_bytes(), 8 * 4 * 4);
        assert_eq!(compositor.frames(), 1);
        for y in 0..4 {
            for x in 0..8 {
                assert_eq!(surface.pixel(x, y), 0x0011_2233);
            }
        }
    }

    #[test]
    fn identical_frames_copy_nothing() {
        let mut compositor = Compositor::new(32, 16).unwrap();
        let mut surface = Surface::new(32, 16);
        screen_fill(&mut compositor, &mut surface.fb, 0x00ab_cdef);
        let before = compositor.bytes_copied();
        compositor.take_dirty();

        let dirty = compositor.present(&mut surface.fb);

        assert_eq!(dirty, Rect::empty());
        assert_eq!(compositor.dirty_after_last_present(), Rect::empty());
        assert_eq!(compositor.bytes_copied(), before);
        assert_eq!(compositor.last_present_bytes(), 0);
        assert_eq!(compositor.frames(), 2);
    }

    #[test]
    fn one_changed_row_copies_only_that_row() {
        let mut compositor = Compositor::new(64, 8).unwrap();
        let mut surface = Surface::new(64, 8);
        screen_fill(&mut compositor, &mut surface.fb, 0x0010_1010);

        compositor.with_framebuffer(|fb| {
            fb.fill_rect(0, 3, 64, 1, rkos_gfx::Color::RED);
        });
        let dirty = compositor.present(&mut surface.fb);

        assert_eq!(dirty, Rect::new(0, 3, 64, 1));
        assert_eq!(compositor.bytes_copied(), 64 * 4);
        assert_eq!(surface.pixel(0, 3), 0x00ff_0000);
        assert_eq!(surface.pixel(0, 2), 0x0010_1010);
        assert_eq!(surface.pixel(0, 4), 0x0010_1010);
    }

    #[test]
    fn multiple_spans_in_one_row_stay_separate() {
        let mut compositor = Compositor::new(64, 4).unwrap();
        let mut surface = Surface::new(64, 4);
        screen_fill(&mut compositor, &mut surface.fb, 0);

        // Two isolated pixels far apart: only 2 x 4 bytes may be copied.
        compositor.with_framebuffer(|fb| {
            fb.set_pixel(2, 1, rkos_gfx::Color::WHITE);
            fb.set_pixel(50, 1, rkos_gfx::Color::WHITE);
        });
        let dirty = compositor.present(&mut surface.fb);

        assert_eq!(compositor.bytes_copied(), 2 * 4);
        assert_eq!(dirty, Rect::new(2, 1, 49, 1));
        assert_eq!(surface.pixel(2, 1), 0x00ff_ffff);
        assert_eq!(surface.pixel(50, 1), 0x00ff_ffff);
    }

    #[test]
    fn cursor_move_copies_only_old_and_new_cursor_rects() {
        // Realistic geometry: 1024x768 = 3 MiB, exactly what the kernel uses.
        let mut compositor = Compositor::new(1024, 768).unwrap();
        let mut surface = Surface::new(1024, 768);
        screen_fill(&mut compositor, &mut surface.fb, 0x0011_2233);

        const CW: i32 = 12;
        const CH: i32 = 19;
        let old = (10, 10);
        let new = (700, 300);

        // First frame: draw a cursor-like 12x19 white block.
        compositor.with_framebuffer(|fb| {
            fb.fill_rect(old.0, old.1, CW, CH, rkos_gfx::Color::WHITE);
        });
        compositor.present(&mut surface.fb);
        assert_eq!(compositor.last_present_bytes(), (CW * CH * 4) as u64);
        compositor.take_dirty();
        compositor.take_bytes_copied();

        // Second frame: erase the old position and draw the new one.
        compositor.with_framebuffer(|fb| {
            fb.fill_rect(
                old.0,
                old.1,
                CW,
                CH,
                rkos_gfx::Color::from_rgb32(0x0011_2233),
            );
            fb.fill_rect(new.0, new.1, CW, CH, rkos_gfx::Color::WHITE);
        });
        let dirty = compositor.present(&mut surface.fb);

        // 19 rows x 2 spans x 12 pixels x 4 bytes.
        let expected = 2 * CW as u64 * CH as u64 * 4;
        assert_eq!(compositor.last_present_bytes(), expected);
        assert_eq!(compositor.bytes_copied(), expected);
        // Both cursor rectangles are contained in the dirty union.
        assert!(dirty.contains(old.0, old.1));
        assert!(dirty.contains(new.0 + CW - 1, new.1 + CH - 1));
        // Less than 5 % of the screen (3 MiB) - the whole point of the change.
        assert!(
            compositor.last_present_bytes() * 20 < (1024 * 768 * 4) as u64,
            "present copied too much: {} bytes",
            compositor.last_present_bytes()
        );
        assert_eq!(surface.pixel(new.0 as usize, new.1 as usize), 0x00ff_ffff);
        assert_eq!(surface.pixel(old.0 as usize, old.1 as usize), 0x0011_2233);
    }

    #[test]
    fn present_diffs_against_the_ram_shadow() {
        let mut compositor = Compositor::new(8, 4).unwrap();
        let mut surface = Surface::new(8, 4);
        fill(&mut compositor, 0x0011_2233);
        compositor.present_full(&mut surface.fb);
        compositor.take_bytes_copied();

        // An external write to the destination is not read back by the diff.
        surface.backing[2 * 8 + 3] = 0x00ff_ffff;
        assert_eq!(compositor.present(&mut surface.fb), Rect::empty());
        assert_eq!(compositor.bytes_copied(), 0);
        assert_eq!(surface.pixel(3, 2), 0x00ff_ffff);

        // A backbuffer change still wins and updates the shadow.
        compositor.with_framebuffer(|fb| fb.set_pixel(3, 2, rkos_gfx::Color::GREEN));
        assert_eq!(compositor.present(&mut surface.fb), Rect::new(3, 2, 1, 1));
        assert_eq!(compositor.last_present_bytes(), 4);
        assert_eq!(surface.pixel(3, 2), 0x0000_ff00);
        compositor.take_bytes_copied();
        assert_eq!(compositor.present(&mut surface.fb), Rect::empty());
        assert_eq!(compositor.bytes_copied(), 0);
    }

    #[test]
    fn shader_is_applied_before_the_diff() {
        let mut compositor = Compositor::new(4, 4).unwrap();
        let mut real = Surface::new(4, 4);
        compositor.with_framebuffer(|fb| {
            fb.fill_rect(0, 0, 4, 4, rkos_gfx::Color::hex(0x123456));
        });
        compositor.set_shader(PostShader::Posterize);
        compositor.present_full(&mut real.fb);
        assert_eq!(real.pixel(0, 0), 0x0010_3050);
        // The backbuffer was shaded too, so the next diff compares shaded
        // frames and stays correct.
        assert_eq!(compositor.backbuffer()[0], 0x0010_3050);
    }

    #[test]
    fn shader_is_applied_once_per_frame() {
        let mut compositor = Compositor::new(2, 2).unwrap();
        let mut real = Surface::new(2, 2);
        compositor.with_framebuffer(|fb| fb.clear(rkos_gfx::Color::WHITE));
        compositor.set_shader(PostShader::Sepia);
        compositor.present_full(&mut real.fb);
        let once = real.pixel(0, 0);
        assert_eq!(once, 0x00ff_ffd4);
        // A second present without new drawing must not shade twice.
        compositor.present_full(&mut real.fb);
        assert_eq!(real.pixel(0, 0), once);
        // A freshly painted frame is shaded again.
        compositor.with_framebuffer(|fb| fb.clear(rkos_gfx::Color::WHITE));
        compositor.present_full(&mut real.fb);
        assert_eq!(real.pixel(0, 0), once);
    }

    #[test]
    fn shader_expands_present_rect_by_its_radius() {
        let mut compositor = Compositor::new(16, 16).unwrap();
        let mut real = Surface::new(16, 16);
        compositor.with_framebuffer(|fb| fb.clear(rkos_gfx::Color::WHITE));
        compositor.set_shader(PostShader::Pixelate);
        compositor.present_full(&mut real.fb);
        let dirty = compositor.present_rect(&mut real.fb, Rect::new(8, 8, 1, 1));
        assert_eq!(dirty, Rect::new(5, 5, 7, 7));
    }

    #[test]
    fn overlay_bypasses_backbuffer_and_shadow() {
        let mut compositor = Compositor::new(8, 6).unwrap();
        let mut real = Surface::new(8, 6);
        compositor.with_framebuffer(|fb| {
            fb.fill_rect(0, 0, 8, 6, rkos_gfx::Color::hex(0x112233));
        });

        let mut source = vec![0u32; 4 * 3];
        let overlay = Overlay {
            x: 2,
            y: 1,
            width: 4,
            height: 3,
            stride: 4,
            pixels: &source,
        };
        compositor.present_full_with_overlay(&mut real.fb, Some(&overlay));
        // Outside the overlay: backbuffer; inside: client pixels.
        assert_eq!(real.pixel(1, 1), 0x0011_2233);
        assert_eq!(real.pixel(2, 1), 0);
        assert_eq!(real.pixel(5, 3), 0);

        // The backbuffer was never touched inside the overlay rectangle.
        assert_eq!(compositor.backbuffer()[1 * 8 + 2], 0x0011_2233);

        source[0] = 0x00ff_0000;
        let overlay = Overlay {
            x: 2,
            y: 1,
            width: 4,
            height: 3,
            stride: 4,
            pixels: &source,
        };
        let dirty = compositor.present_with_overlay(&mut real.fb, Some(&overlay));
        assert!(dirty.contains(2, 1));
        assert_eq!(real.pixel(2, 1), 0x00ff_0000);

        // Removing the overlay resynchronises the screen from the backbuffer.
        let dirty = compositor.present_with_overlay(&mut real.fb, None);
        assert!(!dirty.is_empty());
        assert_eq!(real.pixel(2, 1), 0x0011_2233);
    }

    #[test]
    fn take_dirty_clears_but_dirty_after_last_present_does_not() {
        let mut compositor = Compositor::new(16, 4).unwrap();
        let mut surface = Surface::new(16, 4);
        compositor.present_full(&mut surface.fb);
        let dirty = compositor.dirty_after_last_present();
        assert_eq!(dirty, Rect::new(0, 0, 16, 4));

        let taken = compositor.take_dirty();
        assert_eq!(taken, dirty);
        assert_eq!(compositor.take_dirty(), Rect::empty());
        assert_eq!(compositor.dirty_after_last_present(), Rect::empty());
    }

    #[test]
    fn take_bytes_copied_resets_the_counter() {
        let mut compositor = Compositor::new(4, 4).unwrap();
        let mut surface = Surface::new(4, 4);
        compositor.present_full(&mut surface.fb);
        assert_eq!(compositor.take_bytes_copied(), 4 * 4 * 4);
        assert_eq!(compositor.bytes_copied(), 0);
    }

    #[test]
    fn edge_case_320x200() {
        let mut compositor = Compositor::new(320, 200).unwrap();
        assert_eq!(compositor.backbuffer_bytes(), 320 * 200 * 4);
        let mut surface = Surface::new(320, 200);

        compositor.present_full(&mut surface.fb);
        assert_eq!(compositor.bytes_copied(), 320 * 200 * 4);
        assert_eq!(
            compositor.dirty_after_last_present(),
            Rect::new(0, 0, 320, 200)
        );

        // Change the very last row and the very last pixel.
        compositor.take_dirty();
        compositor.with_framebuffer(|fb| {
            fb.fill_rect(0, 199, 320, 1, rkos_gfx::Color::GREEN);
        });
        let dirty = compositor.present(&mut surface.fb);
        assert_eq!(dirty, Rect::new(0, 199, 320, 1));
        assert_eq!(compositor.last_present_bytes(), 320 * 4);
        assert_eq!(surface.pixel(319, 199), 0x0000_ff00);
        // The 320x200 backbuffer is only 250 KiB; its dirty rect must stay
        // inside the surface.
        assert!(dirty.right() <= 320 && dirty.bottom() <= 200);
    }

    #[test]
    fn present_rect_copies_only_the_rect() {
        let mut compositor = Compositor::new(32, 16).unwrap();
        let mut surface = Surface::new(32, 16);
        surface.backing.fill(0x00aa_aaaa);
        fill(&mut compositor, 0x0012_3456);

        let dirty = compositor.present_rect(&mut surface.fb, Rect::new(4, 5, 6, 3));

        assert_eq!(dirty, Rect::new(4, 5, 6, 3));
        assert_eq!(compositor.last_present_bytes(), 6 * 3 * 4);
        // Inside the rectangle: new value.
        assert_eq!(surface.pixel(4, 5), 0x0012_3456);
        assert_eq!(surface.pixel(9, 7), 0x0012_3456);
        // Outside: untouched.
        assert_eq!(surface.pixel(3, 5), 0x00aa_aaaa);
        assert_eq!(surface.pixel(10, 7), 0x00aa_aaaa);
        assert_eq!(surface.pixel(4, 8), 0x00aa_aaaa);
    }

    #[test]
    fn present_rect_clips_to_both_buffers() {
        let mut compositor = Compositor::new(10, 10).unwrap();
        let mut surface = Surface::new(10, 10);
        surface.backing.fill(0x00ff_ffff);
        fill(&mut compositor, 0);

        let dirty = compositor.present_rect(&mut surface.fb, Rect::new(8, 8, 100, 100));

        assert_eq!(dirty, Rect::new(8, 8, 2, 2));
        assert_eq!(compositor.last_present_bytes(), 4 * 4);
        assert_eq!(surface.pixel(9, 9), 0);
    }

    #[test]
    fn smaller_real_framebuffer_is_clipped() {
        let mut compositor = Compositor::new(10, 10).unwrap();
        let mut surface = Surface::new(8, 6);
        fill(&mut compositor, 0x0011_2233);

        let dirty = compositor.present_full(&mut surface.fb);

        assert_eq!(dirty, Rect::new(0, 0, 8, 6));
        assert_eq!(compositor.bytes_copied(), 8 * 6 * 4);
        assert_eq!(surface.pixel(7, 5), 0x0011_2233);
    }

    #[test]
    fn padded_target_keeps_the_row_stride() {
        let mut compositor = Compositor::new(8, 4).unwrap();
        // The real surface has 12 pixels per row; columns 8..12 are padding.
        let mut surface = Surface::with_stride(8, 4, 12);
        surface.backing.fill(0x00aa_aaaa);
        fill(&mut compositor, 0x0012_3456);

        let dirty = compositor.present_full(&mut surface.fb);
        assert_eq!(dirty, Rect::new(0, 0, 8, 4));
        assert_eq!(compositor.bytes_copied(), 8 * 4 * 4);
        for y in 0..4 {
            for x in 0..8 {
                assert_eq!(surface.backing[y * 12 + x], 0x0012_3456);
            }
            for x in 8..12 {
                assert_eq!(surface.backing[y * 12 + x], 0x00aa_aaaa);
            }
        }

        // A single changed pixel only touches its row segment, not the padding.
        compositor.with_framebuffer(|fb| {
            fb.set_pixel(7, 3, rkos_gfx::Color::WHITE);
        });
        let dirty = compositor.present(&mut surface.fb);
        assert_eq!(dirty, Rect::new(7, 3, 1, 1));
        assert_eq!(compositor.last_present_bytes(), 4);
        assert_eq!(surface.backing[3 * 12 + 7], 0x00ff_ffff);
    }

    #[test]
    fn incompatible_real_format_is_ignored() {
        let mut compositor = Compositor::new(4, 4).unwrap();
        let mut backing = Vec::new();
        backing.resize(4 * 4, 0u16);
        let ptr = backing.as_mut_ptr().cast::<u8>();
        // SAFETY: RGB565 uses 2 bytes per pixel; the vector has 16 u16 values
        // and the test buffer is ordinary RAM.
        let mut fb =
            unsafe { Framebuffer::new_ram(ptr, 4, 4, 4, PixelFormat::Rgb565) }.expect("valid geometry");

        let dirty = compositor.present_full(&mut fb);
        assert_eq!(dirty, Rect::empty());
        assert_eq!(compositor.bytes_copied(), 0);
    }

    #[test]
    fn rect_geometry_helpers() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(20, 5, 5, 5);
        assert_eq!(a.union(b), Rect::new(0, 0, 25, 10));
        assert_eq!(a.union(Rect::empty()), a);
        assert_eq!(Rect::empty().union(a), a);
        assert_eq!(
            a.intersection(Rect::new(5, 5, 10, 10)),
            Rect::new(5, 5, 5, 5)
        );
        assert_eq!(a.intersection(b), Rect::empty());
        assert_eq!(a.area(), 100);
        assert_eq!(Rect::empty().area(), 0);
        assert!(a.contains(0, 0));
        assert!(a.contains(9, 9));
        assert!(!a.contains(10, 9));
    }
}
