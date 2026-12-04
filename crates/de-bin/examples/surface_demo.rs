//! Render the surface-server output: a DE window showing a "foreign" app
//! buffer (host demo, no kernel IPC yet).

use std::path::PathBuf;

use rkos_de::theme::Palette;
use rkos_de::wm::Desktop;
use rkos_de_bin::surface_server::SurfaceServer;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_surface::wire::Rect as SurfaceRect;
use rkos_surface::Buffer;

fn main() {
    let (width, height) = (1024usize, 768usize);
    let mut framebuffer_pixels = vec![0u32; width * height];
    let ptr = framebuffer_pixels.as_mut_ptr() as *mut u8;
    // SAFETY: the Vec owns width*height u32 and outlives the framebuffer.
    let mut fb = unsafe { Framebuffer::new(ptr, width, height, width, PixelFormat::Rgb32) }
        .expect("offscreen framebuffer");

    let palette = Palette::orchis_dark();
    let mut desktop = Desktop::new();
    desktop.set_screen_size(width as i32, height as i32);
    desktop.set_clock("20:15");
    desktop.set_launchers(&[
        (1, "Terminal"),
        (2, "Sysinfo"),
        (3, "Dateien"),
        (4, "GameBoy"),
        (5, "Einstellungen"),
        (6, "Editor"),
    ]);
    let mut server = SurfaceServer::new((width as u32, height as u32));

    let (surface_w, surface_h) = (320u32, 180u32);
    assert!(server.create(&mut desktop, 1, surface_w, surface_h));
    let mut pixels = vec![palette.window.to_rgb32(); (surface_w * surface_h) as usize];
    for y in 0..surface_h {
        for x in 0..surface_w {
            let index = (y * surface_w + x) as usize;
            pixels[index] = if y < 28 {
                palette.accent.to_rgb32()
            } else if x % 80 < 4 && y > 40 {
                palette.secondary.to_rgb32()
            } else {
                palette.window.to_rgb32()
            };
        }
    }
    assert!(server.attach_owned(
        1,
        Buffer {
            fd: 0,
            offset: 0,
            stride: surface_w * 4,
            size: (surface_w * surface_h * 4) as usize,
        },
        pixels,
    ));
    assert!(server.damage(1, SurfaceRect::new(0, 0, surface_w, surface_h)));
    assert!(server.commit(1));
    assert!(server.sync(&mut desktop));
    let window = server.window_for(1).unwrap();
    desktop.focus(window);
    desktop.render_with_cursor(&mut fb);

    let path = output_path("de-surface-demo.ppm");
    match write_ppm(&fb, &path) {
        Ok(()) => println!("wrote {}", path.display()),
        Err(error) => {
            eprintln!("could not write {}: {error}", path.display());
            std::process::exit(1);
        }
    }
    println!("surface protocol: CREATE_SURFACE, ATTACH, DAMAGE, COMMIT");
}

fn output_path(name: &str) -> PathBuf {
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
    let _ = std::fs::create_dir_all(&target);
    target.join(name)
}

fn write_ppm(fb: &Framebuffer, path: &std::path::Path) -> std::io::Result<()> {
    let (width, height) = (fb.width(), fb.height());
    let mut data = Vec::with_capacity(width * height * 3 + 32);
    data.extend_from_slice(format!("P6\n{width} {height}\n255\n").as_bytes());
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            let color = fb.get_pixel(x, y).unwrap_or(Color::BLACK);
            data.push(color.r);
            data.push(color.g);
            data.push(color.b);
        }
    }
    std::fs::write(path, &data)
}
