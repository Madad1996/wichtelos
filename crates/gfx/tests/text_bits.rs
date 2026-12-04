use rkos_gfx::{Color, Framebuffer, PixelFormat};

#[test]
fn bitmap_text_is_readable() {
    let (w, h) = (80usize, 16usize);
    let mut pixels = vec![0u32; w * h];
    let bytes = unsafe {
        core::slice::from_raw_parts_mut(pixels.as_mut_ptr() as *mut u8, pixels.len() * 4)
    };
    let mut fb = unsafe { Framebuffer::new_ram(bytes.as_mut_ptr(), w, h, w, PixelFormat::Rgb32) }.unwrap();
    let white = Color { r: 255, g: 255, b: 255, a: 255 };
    fb.draw_text(0, 0, "Terminal", white);
    for y in 0..16 {
        let line: String = (0..w)
            .map(|x| if (pixels[y * w + x] & 0xFF) > 100 { '#' } else { '.' })
            .collect();
        println!("{line}");
    }
}
