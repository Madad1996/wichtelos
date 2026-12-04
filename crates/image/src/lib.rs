//! Image decoding and wallpaper scaling for rkos (`no_std` + `alloc`).
//!
//! The desktop process loads a wallpaper from the VFS and needs three things:
//!
//! 1. **Decode** PNG and JPEG into plain RGBA8 pixels. Both formats are
//!    handled by the pure-Rust [`zune_png`]/[`zune_jpeg`] decoders, which are
//!    compiled without their `std` feature here. Anything else fails cleanly
//!    with [`ImageError::Unsupported`].
//! 2. **Limit**: untrusted files must not exhaust the 32 MiB DE heap. The
//!    header is parsed first and the dimensions are checked against
//!    [`MAX_PIXELS`] / [`MAX_DIMENSION`] *before* any pixel buffer is
//!    allocated.
//! 3. **Scale** the decoded image to the framebuffer while preserving its
//!    aspect ratio. [`scale_to_fit`] fills the screen-sized `0x00RRGGBB`
//!    buffer with the letterbox colour and centres the image (no distortion).
//!
//! Decoding and scaling happen once per wallpaper or display-mode change; the
//! DE caches the scaled pixels and only blits them per frame.
//!
//! # Limits
//!
//! | Limit | Value | Why |
//! |---|---|---|
//! | [`MAX_PIXELS`] | 2,400,000 | RGBA8 decode stays below ~10 MiB, leaving room for the compositor and surfaces in the 32 MiB DE heap |
//! | [`MAX_DIMENSION`] | 4096 | reject absurd single dimensions even when the pixel count fits |
//! | [`MAX_FILE_BYTES`] | 8 MiB | the DE reads the file into one buffer |
//! | [`MAX_SCALED_PIXELS`] | 8,400,000 | 3840x2160 RGBA8 / 33 MiB, above every supported display mode |
//!
//! A 4096x4096 PNG (16.7 M pixels) is therefore rejected with
//! [`ImageError::TooLarge`] instead of exhausting the heap.
//!
//! # Supported PNG variants
//!
//! * colour types greyscale, grey+alpha, RGB, RGBA and palette,
//! * bit depths 1/2/4/8/16 (16-bit is stripped to 8 bit),
//! * all standard filters and Adam7 interlacing (handled by `zune-png`),
//! * `tRNS` transparency.
//!
//! # Supported JPEG variants
//!
//! Baseline and progressive JPEG, greyscale and YCbCr, CMYK is converted by
//! `zune-jpeg`; EXIF orientation is **not** applied (the pixels are used as
//! stored, like most simple wallpaper loaders).
//!
//! # Scaling
//!
//! [`scale_to_fit`] uses [`Filter::Bilinear`] (integer fixed-point, no float,
//! 2x2 taps) or [`Filter::Nearest`]. When the image is upscaled, bilinear
//! smooths the result; when it is downscaled, both filters sample the source
//! without averaging, which is acceptable for wallpapers and keeps the code
//! small. The background (letterbox bars) is filled with the caller's theme
//! colour; transparent source pixels are composited over it.

#![no_std]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;
use zune_png::PngDecoder;

/// Largest accepted image area in pixels (2.4 M, e.g. 1920x1200).
pub const MAX_PIXELS: usize = 2_400_000;
/// Largest accepted width or height.
pub const MAX_DIMENSION: usize = 4096;
/// Largest accepted encoded file size (the DE reads the whole file).
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Largest accepted destination area for [`scale_to_fit`] (3840x2160).
pub const MAX_SCALED_PIXELS: usize = 3840 * 2160;

/// Image container formats the decoder understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
}

impl Format {
    /// Channel name for logs and the settings UI.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
        }
    }
}

/// Why decoding an image failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// The file is empty or too large for the DE.
    Empty,
    /// The file exceeds [`MAX_FILE_BYTES`].
    FileTooLarge,
    /// The container is known but deliberately not supported (GIF, BMP, ...).
    Unsupported(&'static str),
    /// The header claims dimensions/pixels above the limits.
    TooLarge { width: u32, height: u32 },
    /// The file is not a valid PNG/JPEG (truncated, bad CRC, broken stream).
    Corrupt(&'static str),
    /// The decoder returned a colour layout this crate does not convert.
    UnsupportedColorspace,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty image file"),
            Self::FileTooLarge => f.write_str("image file exceeds the 8 MiB limit"),
            Self::Unsupported(name) => write!(f, "{name} is not supported (PNG/JPEG only)"),
            Self::TooLarge { width, height } => write!(
                f,
                "image {width}x{height} exceeds the limit ({} pixels, {} px per side)",
                MAX_PIXELS, MAX_DIMENSION
            ),
            Self::Corrupt(what) => write!(f, "corrupt image: {what}"),
            Self::UnsupportedColorspace => f.write_str("unsupported colour layout"),
        }
    }
}

/// A decoded, tightly packed RGBA8 image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    /// Wrap existing RGBA8 pixels (`width * height * 4` bytes).
    ///
    /// Used by tests, generated textures and callers that already have
    /// decoded pixels; [`Image::decode`] is the file path.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, ImageError> {
        check_dimensions(width, height, MAX_PIXELS)?;
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(ImageError::TooLarge { width, height })?;
        if rgba.len() != expected {
            return Err(ImageError::Corrupt("RGBA buffer size mismatch"));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Decode a PNG or JPEG file with the default limits.
    pub fn decode(bytes: &[u8]) -> Result<Self, ImageError> {
        Self::decode_with_limit(bytes, MAX_PIXELS)
    }

    /// Decode with an explicit pixel limit (tests use a smaller cap).
    pub fn decode_with_limit(bytes: &[u8], max_pixels: usize) -> Result<Self, ImageError> {
        if bytes.is_empty() {
            return Err(ImageError::Empty);
        }
        if bytes.len() > MAX_FILE_BYTES {
            return Err(ImageError::FileTooLarge);
        }
        match format(bytes)? {
            Format::Png => decode_png(bytes, max_pixels),
            Format::Jpeg => decode_jpeg(bytes, max_pixels),
        }
    }

    /// Image width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Image height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Tightly packed RGBA8 pixels.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Owned RGBA8 pixels.
    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }

    /// One RGBA pixel, or `None` outside the image.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = (y as usize * self.width as usize + x as usize) * 4;
        let bytes = self.rgba.get(index..index + 4)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }
}

/// Detect the container format from the magic bytes.
///
/// Known-but-unsupported formats return [`ImageError::Unsupported`] with a
/// readable name so the DE can log why a file was skipped.
pub fn format(bytes: &[u8]) -> Result<Format, ImageError> {
    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.starts_with(&PNG) {
        return Ok(Format::Png);
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Ok(Format::Jpeg);
    }
    let unsupported = if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "GIF"
    } else if bytes.starts_with(b"BM") {
        "BMP"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "WebP"
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        "TIFF"
    } else {
        "unknown format"
    };
    Err(ImageError::Unsupported(unsupported))
}

fn check_dimensions(width: u32, height: u32, max_pixels: usize) -> Result<(), ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError::Corrupt("zero dimensions"));
    }
    if width as usize > MAX_DIMENSION || height as usize > MAX_DIMENSION {
        return Err(ImageError::TooLarge { width, height });
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or(ImageError::TooLarge { width, height })?;
    if pixels > max_pixels.min(MAX_PIXELS) {
        return Err(ImageError::TooLarge { width, height });
    }
    Ok(())
}

fn decode_png(bytes: &[u8], max_pixels: usize) -> Result<Image, ImageError> {
    let options = DecoderOptions::default().png_set_strip_to_8bit(true);
    let mut decoder = PngDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|_| ImageError::Corrupt("PNG header"))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or(ImageError::Corrupt("PNG missing dimensions"))?;
    let width = u32::try_from(width).map_err(|_| ImageError::TooLarge {
        width: u32::MAX,
        height: u32::MAX,
    })?;
    let height = u32::try_from(height).map_err(|_| ImageError::TooLarge {
        width,
        height: u32::MAX,
    })?;
    check_dimensions(width, height, max_pixels)?;

    let colorspace = decoder
        .colorspace()
        .ok_or(ImageError::Corrupt("PNG missing colour type"))?;
    let components = colorspace.num_components();
    if !matches!(
        colorspace,
        ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA
    ) || components == 0
    {
        return Err(ImageError::UnsupportedColorspace);
    }
    let decoded_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(components))
        .ok_or(ImageError::TooLarge { width, height })?;
    let mut decoded = vec![0u8; decoded_len];
    decoder
        .decode_into(&mut decoded)
        .map_err(|_| ImageError::Corrupt("PNG data"))?;
    let rgba = rgba_from(decoded, colorspace)?;
    Image::from_rgba(width, height, rgba)
}

fn decode_jpeg(bytes: &[u8], max_pixels: usize) -> Result<Image, ImageError> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|_| ImageError::Corrupt("JPEG header"))?;
    let info = decoder
        .info()
        .ok_or(ImageError::Corrupt("JPEG missing dimensions"))?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    check_dimensions(width, height, max_pixels)?;

    let colorspace = decoder.output_colorspace().unwrap_or(ColorSpace::RGB);
    let components = colorspace.num_components();
    if components == 0 {
        return Err(ImageError::UnsupportedColorspace);
    }
    let decoded_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(components))
        .ok_or(ImageError::TooLarge { width, height })?;
    let mut decoded = vec![0u8; decoded_len];
    decoder
        .decode_into(&mut decoded)
        .map_err(|_| ImageError::Corrupt("JPEG data"))?;
    let rgba = rgba_from(decoded, colorspace)?;
    Image::from_rgba(width, height, rgba)
}

/// Expand RGB/greyscale pixels to RGBA without another full-size image copy
/// where the layout already is RGBA.
fn rgba_from(decoded: Vec<u8>, colorspace: ColorSpace) -> Result<Vec<u8>, ImageError> {
    let pixels = match colorspace {
        ColorSpace::RGBA => return Ok(decoded),
        ColorSpace::RGB => decoded.len() / 3,
        ColorSpace::Luma => decoded.len(),
        ColorSpace::LumaA => decoded.len() / 2,
        _ => return Err(ImageError::UnsupportedColorspace),
    };
    let mut rgba = vec![0u8; pixels * 4];
    match colorspace {
        ColorSpace::RGB => {
            for (source, target) in decoded.chunks_exact(3).zip(rgba.chunks_exact_mut(4)) {
                target[0] = source[0];
                target[1] = source[1];
                target[2] = source[2];
                target[3] = 0xff;
            }
        }
        ColorSpace::Luma => {
            for (source, target) in decoded.iter().zip(rgba.chunks_exact_mut(4)) {
                target[0] = *source;
                target[1] = *source;
                target[2] = *source;
                target[3] = 0xff;
            }
        }
        ColorSpace::LumaA => {
            for (source, target) in decoded.chunks_exact(2).zip(rgba.chunks_exact_mut(4)) {
                target[0] = source[0];
                target[1] = source[0];
                target[2] = source[0];
                target[3] = source[1];
            }
        }
        // Handled by the early return / match arm above.
        _ => return Err(ImageError::UnsupportedColorspace),
    }
    Ok(rgba)
}

/// Scaling filter for [`scale_to_fit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// Nearest neighbour: fastest, blocky when upscaling.
    Nearest,
    /// Integer bilinear interpolation (2x2 taps): smoother, still allocation
    /// free and deterministic.
    Bilinear,
}

/// Where the scaled image ended up inside the destination buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Placement {
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// Fit `(width, height)` into `(max_width, max_height)` while preserving the
/// aspect ratio. The result is at least 1x1 and never exceeds the box. Small
/// images are upscaled so one side always fills the box.
///
/// The comparison is integer-only: `width * max_height` decides whether the
/// width or the height is the limiting side.
pub fn fit(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_width == 0 || max_height == 0 {
        return (0, 0);
    }
    let scaled_width = (width as u64) * (max_height as u64);
    let scaled_height = (height as u64) * (max_width as u64);
    if scaled_width >= scaled_height {
        // Width is the limiting side.
        let scaled = ((height as u64) * (max_width as u64) + width as u64 / 2) / width as u64;
        (max_width, (scaled as u32).clamp(1, max_height))
    } else {
        let scaled = ((width as u64) * (max_height as u64) + height as u64 / 2) / height as u64;
        ((scaled as u32).clamp(1, max_width), max_height)
    }
}

/// Scale `image` into a full `dst_width * dst_height` `0x00RRGGBB` buffer.
///
/// The destination is resized and filled with `background` (the theme's
/// desktop colour), then the aspect-preserving image is drawn centred. This
/// never distorts: wide images get top/bottom bars, tall images left/right
/// bars. Transparent source pixels are composited over `background`.
///
/// Returns the placement, or `None` when the destination size is invalid or
/// above [`MAX_SCALED_PIXELS`].
pub fn scale_to_fit(
    image: &Image,
    dst_width: u32,
    dst_height: u32,
    background: u32,
    filter: Filter,
    out: &mut Vec<u32>,
) -> Option<Placement> {
    if dst_width == 0 || dst_height == 0 {
        return None;
    }
    let total = (dst_width as usize).checked_mul(dst_height as usize)?;
    if total > MAX_SCALED_PIXELS {
        return None;
    }
    if image.width == 0 || image.height == 0 {
        return None;
    }
    out.clear();
    out.resize(total, background);
    let (fit_width, fit_height) = fit(image.width, image.height, dst_width, dst_height);
    if fit_width == 0 || fit_height == 0 {
        return None;
    }
    let x = (dst_width - fit_width) / 2;
    let y = (dst_height - fit_height) / 2;
    match filter {
        Filter::Nearest => scale_nearest(
            image, fit_width, fit_height, x, y, dst_width, background, out,
        ),
        Filter::Bilinear => scale_bilinear(
            image, fit_width, fit_height, x, y, dst_width, background, out,
        ),
    }
    Some(Placement {
        x,
        y,
        width: fit_width,
        height: fit_height,
    })
}

fn scale_nearest(
    image: &Image,
    width: u32,
    height: u32,
    offset_x: u32,
    offset_y: u32,
    dst_width: u32,
    background: u32,
    out: &mut [u32],
) {
    for dy in 0..height {
        let sy = ((dy as u64 * image.height as u64) / height as u64) as u32;
        let row = (offset_y + dy) as usize * dst_width as usize + offset_x as usize;
        for dx in 0..width {
            let sx = ((dx as u64 * image.width as u64) / width as u64) as u32;
            let pixel = image.pixel(sx, sy).unwrap_or([0, 0, 0, 0]);
            out[row + dx as usize] = composite(pixel, background);
        }
    }
}

fn scale_bilinear(
    image: &Image,
    width: u32,
    height: u32,
    offset_x: u32,
    offset_y: u32,
    dst_width: u32,
    background: u32,
    out: &mut [u32],
) {
    // Fixed-point source coordinate: 8 fractional bits. `dst-1` avoids
    // sampling beyond the last source pixel at the right/bottom edge.
    let source_width = image.width.saturating_sub(1);
    let source_height = image.height.saturating_sub(1);
    for dy in 0..height {
        let sy_fp = if height > 1 {
            (dy as u64 * source_height as u64 * 256) / (height - 1) as u64
        } else {
            0
        };
        let y0 = (sy_fp >> 8) as u32;
        let y1 = (y0 + 1).min(image.height - 1);
        let wy = (sy_fp & 0xff) as u32;
        let row = (offset_y + dy) as usize * dst_width as usize + offset_x as usize;
        for dx in 0..width {
            let sx_fp = if width > 1 {
                (dx as u64 * source_width as u64 * 256) / (width - 1) as u64
            } else {
                0
            };
            let x0 = (sx_fp >> 8) as u32;
            let x1 = (x0 + 1).min(image.width - 1);
            let wx = (sx_fp & 0xff) as u32;

            let p00 = image.pixel(x0, y0).unwrap_or([0, 0, 0, 0]);
            let p10 = image.pixel(x1, y0).unwrap_or([0, 0, 0, 0]);
            let p01 = image.pixel(x0, y1).unwrap_or([0, 0, 0, 0]);
            let p11 = image.pixel(x1, y1).unwrap_or([0, 0, 0, 0]);
            out[row + dx as usize] = composite(interpolate(p00, p10, p01, p11, wx, wy), background);
        }
    }
}

/// Blend one RGBA pixel over an opaque `0x00RRGGBB` background.
fn composite(pixel: [u8; 4], background: u32) -> u32 {
    let [r, g, b, a] = pixel;
    if a == 255 {
        return ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
    }
    if a == 0 {
        return background;
    }
    let alpha = a as u32;
    let inverse = 255 - alpha;
    let blend =
        |fg: u8, bg: u32| -> u32 { (fg as u32 * alpha + (bg & 0xff) * inverse + 127) / 255 };
    let red = blend(r, (background >> 16) & 0xff);
    let green = blend(g, (background >> 8) & 0xff);
    let blue = blend(b, background & 0xff);
    (red << 16) | (green << 8) | blue
}

fn interpolate(
    p00: [u8; 4],
    p10: [u8; 4],
    p01: [u8; 4],
    p11: [u8; 4],
    wx: u32,
    wy: u32,
) -> [u8; 4] {
    let mut result = [0u8; 4];
    for channel in 0..4 {
        let top = p00[channel] as u32 * (256 - wx) + p10[channel] as u32 * wx;
        let bottom = p01[channel] as u32 * (256 - wx) + p11[channel] as u32 * wx;
        // 256*256 = 65536; round to nearest.
        result[channel] = ((top * (256 - wy) + bottom * wy + 32_768) / 65_536) as u8;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Image {
        let mut rgba = Vec::new();
        for y in 0..height {
            for x in 0..width {
                rgba.extend_from_slice(&pixel(x, y));
            }
        }
        Image::from_rgba(width, height, rgba).expect("valid image")
    }

    #[test]
    fn fit_preserves_aspect_ratio() {
        assert_eq!(fit(1920, 1080, 1024, 768), (1024, 576));
        assert_eq!(fit(1080, 1920, 1024, 768), (432, 768));
        assert_eq!(fit(800, 600, 1024, 768), (1024, 768));
        assert_eq!(fit(1024, 768, 1024, 768), (1024, 768));
        assert_eq!(fit(4, 4, 8, 8), (8, 8));
        assert_eq!(fit(0, 10, 1024, 768), (0, 0));
        assert_eq!(fit(10, 10, 0, 768), (0, 0));
        // Rounding stays within the box and keeps the ratio within a pixel.
        let (width, height) = fit(1001, 333, 320, 200);
        assert!(width <= 320 && height <= 200);
        assert!((width as i64 * 333 - height as i64 * 1001).abs() <= 1001);
    }

    #[test]
    fn scale_centres_and_letterboxes() {
        let source = image(4, 2, |x, _| [x as u8 * 10, 20, 30, 255]);
        let mut out = Vec::new();
        let placement =
            scale_to_fit(&source, 8, 8, 0x11_22_33, Filter::Nearest, &mut out).expect("scaled");
        assert_eq!(
            placement,
            Placement {
                x: 0,
                y: 2,
                width: 8,
                height: 4
            }
        );
        assert_eq!(out.len(), 64);
        // Letterbox rows keep the background colour.
        assert_eq!(out[0], 0x11_22_33);
        assert_eq!(out[8], 0x11_22_33);
        // First and last image rows are coloured (the right edge samples the
        // last source column, x = 3 -> red 30).
        assert_eq!(out[2 * 8], 0x00_14_1e);
        assert_eq!(out[5 * 8 + 7], 0x1e_14_1e);
    }

    #[test]
    fn scale_nearest_keeps_source_colours() {
        let source = image(2, 2, |x, y| {
            if x == 0 && y == 0 {
                [255, 0, 0, 255]
            } else if x == 1 && y == 0 {
                [0, 255, 0, 255]
            } else if x == 0 {
                [0, 0, 255, 255]
            } else {
                [255, 255, 255, 255]
            }
        });
        let mut out = Vec::new();
        let placement = scale_to_fit(&source, 4, 4, 0, Filter::Nearest, &mut out).unwrap();
        assert_eq!(
            placement,
            Placement {
                x: 0,
                y: 0,
                width: 4,
                height: 4
            }
        );
        assert_eq!(out[0], 0x00ff0000);
        assert_eq!(out[3], 0x0000ff00);
        assert_eq!(out[12], 0x000000ff);
        assert_eq!(out[15], 0x00ffffff);
    }

    #[test]
    fn bilinear_interpolates_between_neighbours() {
        let source = image(2, 1, |x, _| {
            if x == 0 {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            }
        });
        let mut out = Vec::new();
        scale_to_fit(&source, 4, 2, 0, Filter::Bilinear, &mut out).unwrap();
        assert_eq!(out[0], 0x000000);
        assert_eq!(out[1], 0x555555);
        assert_eq!(out[2], 0xa9a9a9);
        assert_eq!(out[3], 0xffffff);
    }

    #[test]
    fn transparency_composites_over_background() {
        let source = image(1, 1, |_, _| [255, 0, 0, 0]);
        let mut out = Vec::new();
        scale_to_fit(&source, 2, 2, 0x00_00_ff, Filter::Nearest, &mut out).unwrap();
        assert!(out.iter().all(|pixel| *pixel == 0x00_00_ff));

        let half = image(1, 1, |_, _| [255, 0, 0, 128]);
        scale_to_fit(&half, 1, 1, 0x00_00_00, Filter::Nearest, &mut out).unwrap();
        let red = (out[0] >> 16) & 0xff;
        assert!((126..=129).contains(&red), "red={red}");
        assert_eq!(out[0] & 0xff, 0);
    }

    #[test]
    fn destination_limit_is_enforced() {
        let source = image(1, 1, |_, _| [1, 2, 3, 255]);
        let mut out = Vec::new();
        assert!(scale_to_fit(&source, 0, 10, 0, Filter::Nearest, &mut out).is_none());
        assert!(scale_to_fit(&source, 5000, 5000, 0, Filter::Nearest, &mut out).is_none());
    }

    #[test]
    fn limits_reject_oversized_images() {
        assert!(matches!(
            Image::from_rgba(4096, 4096, Vec::new()),
            Err(ImageError::TooLarge { .. })
        ));
        assert!(matches!(
            Image::from_rgba(MAX_DIMENSION as u32 + 1, 1, Vec::new()),
            Err(ImageError::TooLarge { .. })
        ));
        assert!(matches!(
            Image::from_rgba(0, 1, Vec::new()),
            Err(ImageError::Corrupt(_))
        ));
    }

    #[test]
    fn unknown_and_unsupported_formats_are_reported() {
        assert!(matches!(
            format(b"GIF89a...."),
            Err(ImageError::Unsupported("GIF"))
        ));
        assert!(matches!(
            format(b"RIFF\0\0\0\0WEBPVP8 "),
            Err(ImageError::Unsupported("WebP"))
        ));
        assert!(matches!(
            Image::decode(b"not an image"),
            Err(ImageError::Unsupported("unknown format"))
        ));
        assert!(matches!(Image::decode(b""), Err(ImageError::Empty)));
    }
}
