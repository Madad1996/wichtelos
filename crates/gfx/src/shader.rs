//! Software post-processing "shaders" for a finished `XRGB8888` frame.
//!
//! There is no GPU: every effect is a plain in-place pass over the pixel
//! buffer. [`PostShader::apply`] never allocates and [`PostShader::None`]
//! returns immediately, so the disabled state costs nothing.
//!
//! All effects are deterministic and operate on `0x00RRGGBB` pixels. The
//! unused top byte is preserved by the channel-shifting effects.

/// A whole-frame post-processing effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PostShader {
    /// No effect (exact no-op).
    #[default]
    None,
    /// Scanlines plus a slight edge falloff.
    Crt,
    /// Every second row darkened.
    Scanlines,
    /// Radial darkening towards the corners.
    Vignette,
    /// 4x4 Bayer ordered dithering to 1-bit black/white.
    Dither,
    /// Five bits per channel (8-bit values masked with `0xF8`).
    Posterize,
    /// Fixed-point sepia matrix.
    Sepia,
    /// Red shifted right and blue shifted left by one pixel.
    Chromatic,
    /// 4x4 block average.
    Pixelate,
    /// Separable 3x3 box blur.
    Blur,
}

/// All shaders in cycle order (F7/F8 and the settings index use this).
pub const ALL: [PostShader; 10] = [
    PostShader::None,
    PostShader::Crt,
    PostShader::Scanlines,
    PostShader::Vignette,
    PostShader::Dither,
    PostShader::Posterize,
    PostShader::Sepia,
    PostShader::Chromatic,
    PostShader::Pixelate,
    PostShader::Blur,
];

/// Largest width [`PostShader::Blur`] can process with its fixed row buffers.
pub const MAX_WIDTH: usize = 4096;

/// 4x4 Bayer threshold matrix (values 0..=15).
const BAYER4: [[u32; 4]; 4] = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
];

#[inline]
fn unpack(pixel: u32) -> (u32, u32, u32) {
    ((pixel >> 16) & 0xff, (pixel >> 8) & 0xff, pixel & 0xff)
}

#[inline]
fn pack(r: u32, g: u32, b: u32) -> u32 {
    ((r & 0xff) << 16) | ((g & 0xff) << 8) | (b & 0xff)
}

/// Scale a channel by `factor` (0..=256, 256 = unchanged).
#[inline]
fn scale(channel: u32, factor: u32) -> u32 {
    ((channel * factor) >> 8).min(255)
}

#[inline]
fn scale_pixel(pixel: u32, factor: u32) -> u32 {
    let (r, g, b) = unpack(pixel);
    pack(scale(r, factor), scale(g, factor), scale(b, factor))
}

impl PostShader {
    /// Canonical (lower-case) settings value.
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Crt => "crt",
            Self::Scanlines => "scanlines",
            Self::Vignette => "vignette",
            Self::Dither => "dither",
            Self::Posterize => "posterize",
            Self::Sepia => "sepia",
            Self::Chromatic => "chromatic",
            Self::Pixelate => "pixelate",
            Self::Blur => "blur",
        }
    }

    /// Parse a settings value (case-insensitive, `-`/`_` ignored).
    pub fn from_name(value: &str) -> Option<Self> {
        let mut normalized = [0u8; 16];
        let mut len = 0usize;
        for byte in value.bytes() {
            if byte == b'-' || byte == b'_' {
                continue;
            }
            if len >= normalized.len() {
                return None;
            }
            normalized[len] = byte.to_ascii_lowercase();
            len += 1;
        }
        match &normalized[..len] {
            b"none" => Some(Self::None),
            b"crt" => Some(Self::Crt),
            b"scanlines" => Some(Self::Scanlines),
            b"vignette" => Some(Self::Vignette),
            b"dither" => Some(Self::Dither),
            b"posterize" => Some(Self::Posterize),
            b"sepia" => Some(Self::Sepia),
            b"chromatic" => Some(Self::Chromatic),
            b"pixelate" => Some(Self::Pixelate),
            b"blur" => Some(Self::Blur),
            _ => None,
        }
    }

    /// One-based position in [`ALL`] (for the `(2/10)` log).
    pub const fn index(self) -> usize {
        match self {
            Self::None => 1,
            Self::Crt => 2,
            Self::Scanlines => 3,
            Self::Vignette => 4,
            Self::Dither => 5,
            Self::Posterize => 6,
            Self::Sepia => 7,
            Self::Chromatic => 8,
            Self::Pixelate => 9,
            Self::Blur => 10,
        }
    }

    /// Number of shaders including [`PostShader::None`].
    pub const fn count() -> usize {
        ALL.len()
    }

    /// Next shader in cycle order (F7).
    pub const fn next(self) -> Self {
        match self {
            Self::None => Self::Crt,
            Self::Crt => Self::Scanlines,
            Self::Scanlines => Self::Vignette,
            Self::Vignette => Self::Dither,
            Self::Dither => Self::Posterize,
            Self::Posterize => Self::Sepia,
            Self::Sepia => Self::Chromatic,
            Self::Chromatic => Self::Pixelate,
            Self::Pixelate => Self::Blur,
            Self::Blur => Self::None,
        }
    }

    /// Previous shader in cycle order (F8).
    pub const fn previous(self) -> Self {
        match self {
            Self::None => Self::Blur,
            Self::Crt => Self::None,
            Self::Scanlines => Self::Crt,
            Self::Vignette => Self::Scanlines,
            Self::Dither => Self::Vignette,
            Self::Posterize => Self::Dither,
            Self::Sepia => Self::Posterize,
            Self::Chromatic => Self::Sepia,
            Self::Pixelate => Self::Chromatic,
            Self::Blur => Self::Pixelate,
        }
    }

    /// Extra pixels around a changed rectangle that the effect can touch.
    pub const fn radius(self) -> usize {
        match self {
            Self::None => 0,
            Self::Chromatic => 1,
            Self::Blur => 1,
            Self::Pixelate => 3,
            _ => 0,
        }
    }

    /// Apply the effect in place.
    ///
    /// `stride` is the row pitch in pixels and must be at least `w`. `pixels`
    /// must contain at least `stride * h` entries; invalid geometry is ignored
    /// (drawing code must never panic).
    pub fn apply(&self, pixels: &mut [u32], w: usize, h: usize, stride: usize) {
        if *self == Self::None || w == 0 || h == 0 || stride < w {
            return;
        }
        let Some(len) = stride.checked_mul(h) else {
            return;
        };
        if pixels.len() < len {
            return;
        }
        match self {
            Self::None => {}
            Self::Crt => apply_crt(pixels, w, h, stride),
            Self::Scanlines => apply_scanlines(pixels, w, h, stride),
            Self::Vignette => apply_vignette(pixels, w, h, stride),
            Self::Dither => apply_dither(pixels, w, h, stride),
            Self::Posterize => apply_posterize(pixels, w, h, stride),
            Self::Sepia => apply_sepia(pixels, w, h, stride),
            Self::Chromatic => apply_chromatic(pixels, w, h, stride),
            Self::Pixelate => apply_pixelate(pixels, w, h, stride),
            Self::Blur => apply_blur(pixels, w, h, stride),
        }
    }
}

fn apply_scanlines(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    let mut y = 1;
    while y < h {
        let row = &mut pixels[y * stride..y * stride + w];
        for pixel in row.iter_mut() {
            *pixel = scale_pixel(*pixel, 192);
        }
        y += 2;
    }
}

fn apply_crt(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    let margin_x = (w / 16).max(1);
    let margin_y = (h / 16).max(1);
    for y in 0..h {
        let edge_y = y.min(h - 1 - y);
        let y_factor = if edge_y < margin_y {
            160 + (edge_y as u32 * 96 / margin_y as u32)
        } else {
            256
        };
        let scan = if y & 1 == 1 { 192 } else { 256 };
        let row = &mut pixels[y * stride..y * stride + w];
        for (x, pixel) in row.iter_mut().enumerate() {
            let edge_x = x.min(w - 1 - x);
            let x_factor = if edge_x < margin_x {
                160 + (edge_x as u32 * 96 / margin_x as u32)
            } else {
                256
            };
            let factor = (scan * x_factor / 256) * y_factor / 256;
            *pixel = scale_pixel(*pixel, factor);
        }
    }
}

fn apply_vignette(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    let half_w = w as i64;
    let half_h = h as i64;
    for y in 0..h {
        // Normalised vertical distance in -256..=256, squared per row.
        let dy = (2 * y as i64 + 1 - half_h) * 256 / half_h;
        let dy2 = dy * dy;
        let row = &mut pixels[y * stride..y * stride + w];
        for (x, pixel) in row.iter_mut().enumerate() {
            let dx = (2 * x as i64 + 1 - half_w) * 256 / half_w;
            let d2 = (dx * dx + dy2) as u32;
            // 160/131072 keeps the corners at about one third brightness.
            let factor = (256 - (d2 * 160 / 131_072).min(192)).max(64);
            *pixel = scale_pixel(*pixel, factor);
        }
    }
}

fn apply_dither(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    for y in 0..h {
        let thresholds = &BAYER4[y & 3];
        let row = &mut pixels[y * stride..y * stride + w];
        for (x, pixel) in row.iter_mut().enumerate() {
            let (r, g, b) = unpack(*pixel);
            let luminance = (r * 77 + g * 150 + b * 29) >> 8;
            let threshold = thresholds[x & 3] * 16 + 8;
            *pixel = if luminance > threshold {
                0x00ff_ffff
            } else {
                0
            };
        }
    }
}

fn apply_posterize(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    for y in 0..h {
        let row = &mut pixels[y * stride..y * stride + w];
        for pixel in row.iter_mut() {
            *pixel &= 0x00f8_f8f8;
        }
    }
}

fn apply_sepia(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    for y in 0..h {
        let row = &mut pixels[y * stride..y * stride + w];
        for pixel in row.iter_mut() {
            let (r, g, b) = unpack(*pixel);
            let nr = ((r * 100 + g * 197 + b * 49) >> 8).min(255);
            let ng = ((r * 87 + g * 173 + b * 43) >> 8).min(255);
            let nb = ((r * 61 + g * 121 + b * 31) >> 8).min(255);
            *pixel = pack(nr, ng, nb);
        }
    }
}

fn apply_chromatic(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    if w < 2 {
        return;
    }
    for y in 0..h {
        let row = &mut pixels[y * stride..y * stride + w];
        // Red from the right neighbour (left to right keeps that pixel
        // unmodified), then blue from the left neighbour in a second pass.
        for x in 0..w - 1 {
            let red = (row[x + 1] >> 16) & 0xff;
            row[x] = (row[x] & 0xff00_ffff) | (red << 16);
        }
        for x in (1..w).rev() {
            let blue = row[x - 1] & 0xff;
            row[x] = (row[x] & 0xffff_ff00) | blue;
        }
    }
}

fn apply_pixelate(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    let mut by = 0;
    while by < h {
        let bh = (h - by).min(4);
        let mut bx = 0;
        while bx < w {
            let bw = (w - bx).min(4);
            let mut sums = [0u32; 3];
            for dy in 0..bh {
                let row = &pixels[(by + dy) * stride..(by + dy) * stride + w];
                for dx in 0..bw {
                    let (r, g, b) = unpack(row[bx + dx]);
                    sums[0] += r;
                    sums[1] += g;
                    sums[2] += b;
                }
            }
            let count = (bw * bh) as u32;
            let color = pack(sums[0] / count, sums[1] / count, sums[2] / count);
            for dy in 0..bh {
                let row = &mut pixels[(by + dy) * stride..(by + dy) * stride + w];
                for dx in 0..bw {
                    row[bx + dx] = color;
                }
            }
            bx += 4;
        }
        by += 4;
    }
}

fn apply_blur(pixels: &mut [u32], w: usize, h: usize, stride: usize) {
    if w > MAX_WIDTH {
        // Fixed-size row buffers; the display maximum (3840) fits.
        return;
    }
    // Horizontal pass with one scratch row.
    let mut scratch = [0u32; MAX_WIDTH];
    for y in 0..h {
        let row_start = y * stride;
        scratch[..w].copy_from_slice(&pixels[row_start..row_start + w]);
        for x in 0..w {
            let left = scratch[x.saturating_sub(1)];
            let center = scratch[x];
            let right = scratch[(x + 1).min(w - 1)];
            let (lr, lg, lb) = unpack(left);
            let (cr, cg, cb) = unpack(center);
            let (rr, rg, rb) = unpack(right);
            pixels[row_start + x] = pack(
                (lr + cr + rr) / 3,
                (lg + cg + rg) / 3,
                (lb + cb + rb) / 3,
            );
        }
    }
    // Vertical pass: rolling original rows. Writing row y only affects rows
    // below it, which are still unread.
    let mut previous = [0u32; MAX_WIDTH];
    let mut current = [0u32; MAX_WIDTH];
    let mut next = [0u32; MAX_WIDTH];
    current[..w].copy_from_slice(&pixels[..w]);
    previous[..w].copy_from_slice(&current[..w]);
    for y in 0..h {
        let next_y = (y + 1).min(h - 1);
        let next_start = next_y * stride;
        next[..w].copy_from_slice(&pixels[next_start..next_start + w]);
        let row_start = y * stride;
        for x in 0..w {
            let (pr, pg, pb) = unpack(previous[x]);
            let (cr, cg, cb) = unpack(current[x]);
            let (nr, ng, nb) = unpack(next[x]);
            pixels[row_start + x] = pack(
                (pr + cr + nr) / 3,
                (pg + cg + ng) / 3,
                (pb + cb + nb) / 3,
            );
        }
        previous[..w].copy_from_slice(&current[..w]);
        current[..w].copy_from_slice(&next[..w]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize) -> Vec<u32> {
        vec![0u32; w * h]
    }

    #[test]
    fn none_is_an_exact_no_op() {
        let mut pixels = [0x0012_3456u32, 0x00ff_ffff, 0x0000_00ff, 0x0010_2030];
        let before = pixels;
        PostShader::None.apply(&mut pixels, 2, 2, 2);
        assert_eq!(pixels, before);
    }

    #[test]
    fn scanlines_darken_only_odd_rows() {
        let mut pixels = [0x00ff_ffffu32; 4 * 4];
        PostShader::Scanlines.apply(&mut pixels, 4, 4, 4);
        assert_eq!(pixels[0], 0x00ff_ffff);
        assert_eq!(pixels[4], 0x00bf_bfbf);
        assert_eq!(pixels[8], 0x00ff_ffff);
        assert_eq!(pixels[12], 0x00bf_bfbf);
    }

    #[test]
    fn crt_is_darker_at_the_corner_than_in_the_center() {
        let (w, h) = (16, 16);
        let mut pixels = vec![0x00ff_ffffu32; w * h];
        PostShader::Crt.apply(&mut pixels, w, h, w);
        let center = pixels[8 * w + 8];
        assert!(pixels[0] < center, "corner {} center {}", pixels[0], center);
        // Odd rows are scanlines even in the centre.
        assert!(pixels[9 * w + 8] < center);
    }

    #[test]
    fn vignette_darkens_the_corners() {
        let (w, h) = (32, 32);
        let mut pixels = vec![0x00ff_ffffu32; w * h];
        PostShader::Vignette.apply(&mut pixels, w, h, w);
        let center = pixels[16 * w + 16];
        let corner = pixels[0];
        assert_eq!(center, 0x00ff_ffff);
        assert!(corner < 0x0080_8080, "corner {corner:#x}");
    }

    #[test]
    fn dither_uses_the_bayer_matrix() {
        // A mid grey: threshold 8 (top-left) is below 128, threshold 12
        // (top row, second column) is above.
        let mut pixels = [0x0080_8080u32; 4];
        PostShader::Dither.apply(&mut pixels, 2, 2, 2);
        assert_eq!(pixels[0], 0x00ff_ffff); // threshold 8
        assert_eq!(pixels[1], 0); // threshold 136
        assert_eq!(pixels[2], 0); // threshold 200
        assert_eq!(pixels[3], 0x00ff_ffff); // threshold 72
    }

    #[test]
    fn posterize_masks_to_five_bits() {
        let mut pixels = [0x0012_3456u32];
        PostShader::Posterize.apply(&mut pixels, 1, 1, 1);
        assert_eq!(pixels[0], 0x0010_3050);
        let mut pixels = [0x00ab_cdefu32];
        PostShader::Posterize.apply(&mut pixels, 1, 1, 1);
        assert_eq!(pixels[0], 0x00a8_c8e8);
    }

    #[test]
    fn sepia_is_deterministic() {
        let mut pixels = [0x00ff_ffffu32];
        PostShader::Sepia.apply(&mut pixels, 1, 1, 1);
        assert_eq!(pixels[0], 0x00ff_ffd4);
        let mut pixels = [0x0000_0000u32];
        PostShader::Sepia.apply(&mut pixels, 1, 1, 1);
        assert_eq!(pixels[0], 0);
        let mut pixels = [0x00ff_0000u32];
        PostShader::Sepia.apply(&mut pixels, 1, 1, 1);
        assert_eq!(pixels[0], 0x0063_563c);
    }

    #[test]
    fn chromatic_shifts_red_right_and_blue_left() {
        // Three pixels: red, green, blue.
        let mut pixels = [0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff];
        PostShader::Chromatic.apply(&mut pixels, 3, 1, 3);
        // Pixel 0 takes red from green (0); the blue channel is unchanged.
        assert_eq!(pixels[0], 0);
        // Pixel 1 keeps green, takes red from blue (0) and blue from red (0).
        assert_eq!(pixels[1], 0x0000_ff00);
        // Pixel 2 keeps its edge red (0) and takes blue from green (0).
        assert_eq!(pixels[2], 0);
    }

    #[test]
    fn pixelate_averages_4x4_blocks() {
        let (w, h) = (8, 8);
        let mut pixels = vec![0u32; w * h];
        for y in 0..4 {
            for x in 0..4 {
                pixels[y * w + x] = 0x00ff_0000;
            }
        }
        PostShader::Pixelate.apply(&mut pixels, w, h, w);
        assert_eq!(pixels[0], 0x00ff_0000);
        assert_eq!(pixels[3 * w + 3], 0x00ff_0000);
        assert_eq!(pixels[4 * w + 4], 0);
        // A mixed block averages to 50 %.
        let mut mixed = vec![0u32; 4 * 4];
        mixed[0] = 0x00ff_ffff;
        PostShader::Pixelate.apply(&mut mixed, 4, 4, 4);
        assert_eq!(mixed[0], 0x000f_0f0f);
        assert_eq!(mixed[15], 0x000f_0f0f);
    }

    #[test]
    fn blur_spreads_a_bright_pixel() {
        let (w, h) = (5, 5);
        let mut pixels = vec![0u32; w * h];
        pixels[2 * w + 2] = 0x00ff_ffff;
        PostShader::Blur.apply(&mut pixels, w, h, w);
        let center = pixels[2 * w + 2];
        assert!(center > 0, "center must stay lit");
        assert_eq!(pixels[2 * w + 1], center);
        assert_eq!(pixels[1 * w + 2], center);
        assert_eq!(pixels[0], 0);
    }

    #[test]
    fn names_roundtrip_and_cycle_in_order() {
        for shader in ALL {
            assert_eq!(PostShader::from_name(shader.name()), Some(shader));
            assert_eq!(shader.next().previous(), shader);
            assert_eq!(shader.previous().next(), shader);
        }
        assert_eq!(PostShader::from_name("CRT"), Some(PostShader::Crt));
        assert_eq!(PostShader::from_name("scan-lines"), Some(PostShader::Scanlines));
        assert_eq!(PostShader::from_name("nope"), None);
        assert_eq!(PostShader::None.index(), 1);
        assert_eq!(PostShader::Blur.index(), 10);
        assert_eq!(PostShader::count(), 10);
    }

    #[test]
    fn invalid_geometry_is_ignored() {
        let mut pixels = [0x00ff_ffffu32; 4];
        PostShader::Blur.apply(&mut pixels, 4, 4, 4); // too short
        PostShader::Crt.apply(&mut pixels, 0, 4, 4);
        PostShader::Crt.apply(&mut pixels, 4, 4, 2); // stride < w
        assert_eq!(pixels, [0x00ff_ffff; 4]);
    }
}
