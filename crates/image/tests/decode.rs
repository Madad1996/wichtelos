//! Host decoder tests: real PNG/JPEG streams, limits, corrupt input and the
//! scaling/caching contract the DE relies on.

use rkos_image::{fit, format, scale_to_fit, Filter, Format, Image, ImageError, MAX_DIMENSION};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn encode_png(width: u32, height: u32, color: png::ColorType, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(pixels).expect("png data");
    }
    out
}

fn encode_jpeg(width: u16, height: u16, rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 95)
        .encode(rgb, width, height, jpeg_encoder::ColorType::Rgb)
        .expect("jpeg encode");
    out
}

/// Rewrite the IHDR width/height of a valid PNG and fix the chunk CRC.
fn patch_png_dimensions(png: &mut [u8], width: u32, height: u32) {
    let ihdr = png
        .windows(4)
        .position(|window| window == b"IHDR")
        .expect("IHDR chunk");
    png[ihdr + 4..ihdr + 8].copy_from_slice(&width.to_be_bytes());
    png[ihdr + 8..ihdr + 12].copy_from_slice(&height.to_be_bytes());
    // CRC covers the chunk type ("IHDR") plus 13 data bytes.
    let crc = crc32fast::hash(&png[ihdr..ihdr + 4 + 13]);
    png[ihdr + 17..ihdr + 21].copy_from_slice(&crc.to_be_bytes());
}

// ---------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------

#[test]
fn png_rgba_decodes_exactly() {
    let pixels = [
        255, 0, 0, 255, 0, 255, 0, 128, //
        0, 0, 255, 255, 255, 255, 255, 0,
    ];
    let bytes = encode_png(2, 2, png::ColorType::Rgba, &pixels);
    let image = Image::decode(&bytes).expect("decoded");
    assert_eq!(format(&bytes), Ok(Format::Png));
    assert_eq!((image.width(), image.height()), (2, 2));
    assert_eq!(image.rgba(), pixels);
    assert_eq!(image.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(image.pixel(1, 0), Some([0, 255, 0, 128]));
    assert_eq!(image.pixel(2, 0), None);
}

#[test]
fn png_rgb_is_expanded_to_opaque_rgba() {
    let pixels = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
    let bytes = encode_png(2, 2, png::ColorType::Rgb, &pixels);
    let image = Image::decode(&bytes).expect("decoded");
    assert_eq!((image.width(), image.height()), (2, 2));
    assert_eq!(image.rgba().len(), 16);
    assert_eq!(image.pixel(0, 0), Some([10, 20, 30, 255]));
    assert_eq!(image.pixel(1, 1), Some([100, 110, 120, 255]));
}

#[test]
fn png_one_pixel_and_greyscale() {
    let rgba = encode_png(1, 1, png::ColorType::Rgba, &[1, 2, 3, 4]);
    let image = Image::decode(&rgba).expect("1x1 rgba");
    assert_eq!((image.width(), image.height()), (1, 1));
    assert_eq!(image.pixel(0, 0), Some([1, 2, 3, 4]));

    let grey = encode_png(1, 1, png::ColorType::Grayscale, &[77]);
    let image = Image::decode(&grey).expect("1x1 grey");
    assert_eq!(image.pixel(0, 0), Some([77, 77, 77, 255]));
}

#[test]
fn png_4096x4096_is_rejected_before_decoding() {
    let mut bytes = encode_png(1, 1, png::ColorType::Rgba, &[1, 2, 3, 255]);
    patch_png_dimensions(&mut bytes, 4096, 4096);
    assert!(matches!(
        Image::decode(&bytes),
        Err(ImageError::TooLarge {
            width: 4096,
            height: 4096
        })
    ));
}

#[test]
fn png_with_too_many_pixels_is_rejected() {
    // 2000x2000 = 4 M pixels: inside the dimension cap, above the pixel cap.
    let mut bytes = encode_png(1, 1, png::ColorType::Rgba, &[1, 2, 3, 255]);
    patch_png_dimensions(&mut bytes, 2000, 2000);
    assert!(matches!(
        Image::decode(&bytes),
        Err(ImageError::TooLarge { .. })
    ));
}

#[test]
fn png_dimension_cap_is_explicit() {
    let mut bytes = encode_png(1, 1, png::ColorType::Rgba, &[1, 2, 3, 255]);
    patch_png_dimensions(&mut bytes, MAX_DIMENSION as u32 + 1, 1);
    assert!(matches!(
        Image::decode(&bytes),
        Err(ImageError::TooLarge { .. })
    ));
}

#[test]
fn png_with_small_explicit_limit_is_rejected() {
    let pixels = vec![0u8; 64 * 64 * 4];
    let bytes = encode_png(64, 64, png::ColorType::Rgba, &pixels);
    assert!(Image::decode(&bytes).is_ok());
    assert!(matches!(
        Image::decode_with_limit(&bytes, 1000),
        Err(ImageError::TooLarge { .. })
    ));
}

#[test]
fn truncated_png_is_corrupt() {
    let bytes = encode_png(2, 2, png::ColorType::Rgba, &[0u8; 16]);
    let truncated = &bytes[..bytes.len() / 2];
    assert!(matches!(
        Image::decode(truncated),
        Err(ImageError::Corrupt(_))
    ));
}

// ---------------------------------------------------------------------------
// JPEG
// ---------------------------------------------------------------------------

#[test]
fn jpeg_decodes_to_rgba() {
    // A 16x8 image with a left red / right blue split survives JPEG's lossy
    // transform well enough to check orientation and channels.
    let mut rgb = Vec::new();
    for _y in 0..8 {
        for x in 0..16 {
            if x < 8 {
                rgb.extend_from_slice(&[230, 20, 20]);
            } else {
                rgb.extend_from_slice(&[20, 20, 230]);
            }
        }
    }
    let bytes = encode_jpeg(16, 8, &rgb);
    let image = Image::decode(&bytes).expect("jpeg decoded");
    assert_eq!(format(&bytes), Ok(Format::Jpeg));
    assert_eq!((image.width(), image.height()), (16, 8));
    let left = image.pixel(1, 4).unwrap();
    let right = image.pixel(14, 4).unwrap();
    assert!(left[0] > 180 && left[2] < 80, "left={left:?}");
    assert!(right[2] > 180 && right[0] < 80, "right={right:?}");
}

#[test]
fn broken_jpeg_is_reported() {
    let bytes = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    assert!(matches!(Image::decode(&bytes), Err(ImageError::Corrupt(_))));
}

// ---------------------------------------------------------------------------
// Scaling integration
// ---------------------------------------------------------------------------

#[test]
fn decoded_png_scales_to_a_screen_without_distortion() {
    let mut pixels = Vec::new();
    for y in 0..4u8 {
        for x in 0..4u8 {
            pixels.extend_from_slice(&[x * 64, y * 64, 0, 255]);
        }
    }
    let bytes = encode_png(4, 4, png::ColorType::Rgba, &pixels);
    let image = Image::decode(&bytes).expect("png");
    let mut canvas = Vec::new();
    let placement =
        scale_to_fit(&image, 8, 6, 0x33_33_33, Filter::Bilinear, &mut canvas).expect("scaled");
    assert_eq!(placement.width, 6);
    assert_eq!(placement.height, 6);
    assert_eq!((placement.x, placement.y), (1, 0));
    assert_eq!(canvas.len(), 48);
    assert_eq!(canvas[0], 0x33_33_33);
    assert_eq!(canvas[7], 0x33_33_33);
    // The top-left image pixel is black, the bottom-right one is orange.
    assert_eq!(canvas[1], 0x000000);
    let bottom_right = canvas[(5 * 8 + 6) as usize];
    assert_eq!((bottom_right >> 16) & 0xff, 192);
    assert_eq!((bottom_right >> 8) & 0xff, 192);
}

#[test]
fn fit_matches_screen_ratios() {
    // The exact sizes the DE uses for the shipped test wallpapers.
    assert_eq!(fit(1600, 1000, 1024, 768), (1024, 640));
    assert_eq!(fit(1200, 900, 1024, 768), (1024, 768));
    assert_eq!(fit(600, 1000, 1024, 768), (461, 768));
}

#[test]
fn shipped_wallpaper_assets_decode() {
    // The example wallpapers packaged into /etc/wallpapers; keep them
    // decodable so a release cannot ship a broken background.
    let berge = Image::decode(include_bytes!("../../../assets/wallpapers/berge.png"))
        .expect("berge.png decodes");
    assert_eq!((berge.width(), berge.height()), (1200, 800));

    let raster = Image::decode(include_bytes!("../../../assets/wallpapers/raster.png"))
        .expect("raster.png decodes");
    assert_eq!((raster.width(), raster.height()), (800, 800));

    let sunset = Image::decode(include_bytes!(
        "../../../assets/wallpapers/sonnenuntergang.png"
    ))
    .expect("sonnenuntergang.png decodes");
    assert_eq!((sunset.width(), sunset.height()), (1600, 1000));

    // JPEG path through zune-jpeg (no_std feature set).
    let wald = Image::decode(include_bytes!("../../../assets/wallpapers/wald.jpg"))
        .expect("wald.jpg decodes");
    assert_eq!((wald.width(), wald.height()), (1024, 640));
}
