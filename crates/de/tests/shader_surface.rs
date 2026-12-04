//! A shader must disable the direct-surface overlay and render the client into
//! the backbuffer (otherwise the shaded frame shows the stale backbuffer).

use std::sync::Arc;

use rkos_de::app::{App, DirectSurface, Rect};
use rkos_de::theme::Palette;
use rkos_de::wm::Desktop;
use rkos_gfx::shader::PostShader;
use rkos_gfx::{Color, Framebuffer, PixelFormat};

struct SurfaceApp {
    source: Arc<Vec<u32>>,
    width: u32,
    height: u32,
}

impl App for SurfaceApp {
    fn title(&self) -> &str {
        "Surface"
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, _palette: &Palette) {
        // Clients paint the same pixels the direct overlay would present.
        let _ = fb.blit_rgb32(
            rect.x,
            rect.y,
            self.width as usize,
            self.height as usize,
            &self.source,
        );
    }

    fn direct_surface(&mut self, rect: Rect, _palette: &Palette) -> Option<DirectSurface> {
        if rect.w as u32 != self.width || rect.h as u32 != self.height {
            return None;
        }
        Some(DirectSurface {
            rect,
            width: self.width as usize,
            height: self.height as usize,
            stride: self.width as usize,
            pixels: Arc::clone(&self.source),
        })
    }
}

struct Offscreen {
    backing: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize) -> Self {
        let mut backing = vec![0u32; width * height];
        let ptr = backing.as_mut_ptr() as *mut u8;
        // SAFETY: the vector owns width*height pixels and outlives the view.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("geometry");
        Self { backing, fb }
    }
}

#[test]
fn shader_renders_the_client_into_the_backbuffer() {
    let mut desktop = Desktop::new();
    desktop.set_screen_size(320, 240);
    let source = Arc::new(vec![Color::BLUE.to_rgb32(); 160 * 120]);
    let app = SurfaceApp {
        source,
        width: 160,
        height: 120,
    };
    let id = desktop.open(app);
    // Keep the pointer off the client so the direct overlay is eligible in
    // the no-shader case (the regression only shows up then).
    let _ = desktop.pointer_move_to(310, 230);
    let client = desktop.window(id).unwrap().client_rect();
    let mut off = Offscreen::new(320, 240);

    // No shader: the direct overlay path presents the blue source as-is.
    desktop.render_present(&mut off.fb, false);
    assert_eq!(
        off.fb.get_pixel(client.x + 5, client.y + 5),
        Some(Color::BLUE),
        "direct overlay must show the client"
    );

    // With a shader the overlay is disabled; the client must be drawn into the
    // backbuffer first and then shaded (posterize keeps blue at 0xF8).
    desktop.set_shader(PostShader::Posterize);
    desktop.render_present(&mut off.fb, false);
    let pixel = off
        .fb
        .get_pixel(client.x + 5, client.y + 5)
        .expect("inside");
    assert_eq!(
        pixel,
        Color::rgb(0, 0, 0xf8),
        "shaded client pixel at ({}, {})",
        client.x + 5,
        client.y + 5
    );
}
