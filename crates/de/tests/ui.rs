//! UI text layer: TTF orientation/geometry on the host renderer.

use rkos_de::ui;
use rkos_gfx::{Color, Framebuffer, PixelFormat};

struct Offscreen {
    backing: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(w: usize, h: usize) -> Self {
        let mut backing = vec![0u32; w * h];
        let ptr = backing.as_mut_ptr() as *mut u8;
        // SAFETY: the Vec owns w*h u32 and outlives the framebuffer.
        let fb = unsafe { Framebuffer::new_ram(ptr, w, h, w, PixelFormat::Rgb32) }.expect("fb");
        Self { backing, fb }
    }

    fn lit(&self, x: i32, y: i32) -> bool {
        self.fb.get_pixel(x, y).is_some_and(|c| c != Color::BLACK)
    }
}

#[test]
fn labels_are_drawn_left_to_right() {
    let mut off = Offscreen::new(120, 40);
    ui::text(&mut off.fb, 20, 30, "L", 20.0, Color::WHITE);
    // The glyph starts at x=20; nothing may appear left of it (mirrored text
    // would put pixels at x < 20 and none right of it).
    assert!(!(0..20).any(|x| (0..40).any(|y| off.lit(x, y))));
    assert!((20..60).any(|x| (0..40).any(|y| off.lit(x, y))));
    assert!(ui::width("L", 20.0) > 0);
    assert!(ui::centered_x("L", 20.0, 0, 120) >= 20);
    assert!(off.backing.iter().any(|p| *p != 0));
}
