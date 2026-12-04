//! Host test for the embedded Inter TTF renderer.

use rkos_gfx::{ttf, Color, Framebuffer, PixelFormat};

fn framebuffer(pixels: &mut [u32], width: usize, height: usize) -> Framebuffer {
    let bytes = unsafe {
        core::slice::from_raw_parts_mut(pixels.as_mut_ptr() as *mut u8, pixels.len() * 4)
    };
    unsafe { Framebuffer::new_ram(bytes.as_mut_ptr(), width, height, width, PixelFormat::Rgb32) }
        .expect("framebuffer")
}

#[test]
fn renders_antialiased_text() {
    let (w, h) = (160, 32);
    let mut pixels = vec![0x0020_2020u32; w * h];
    let mut fb = framebuffer(&mut pixels, w, h);
    let white = Color { r: 255, g: 255, b: 255, a: 255 };
    ttf::draw_text(&mut fb, 4, 22, "rkos", 20.0, white);

    let bright = pixels.iter().filter(|p| (**p & 0xFF) > 200).count();
    let medium = pixels.iter().filter(|p| (**p & 0xFF) > 60).count();
    assert!(bright > 30, "expected lit pixels, got {bright}");
    assert!(medium > bright, "expected antialiased coverage");
    assert!(ttf::text_width("rkos", 20.0) > 20);
    assert!(ttf::line_height(20.0) >= 20);
}
