//! Framework app template: a rectangle and a key counter.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};

use rkos_app::{app_main, App, AppKey};

static KEYS: AtomicU32 = AtomicU32::new(0);

fn main(app: &mut App) {
    app.window("__LABEL__", 480, 320);
    app.on_key(|key| match key {
        AppKey::Escape => KEYS.store(0, Ordering::Relaxed),
        AppKey::Char(_) => {
            KEYS.fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    });
    app.on_frame(|surface| {
        let Some(mut fb) = surface.framebuffer() else {
            return;
        };
        let palette = rkos_app::rkos_theme::Palette::dark();
        fb.clear(palette.window);
        fb.fill_rect(24, 24, 160, 96, palette.accent);
        let text = if KEYS.load(Ordering::Relaxed) == 0 {
            "Taste druecken"
        } else {
            "Tasten gezaehlt"
        };
        fb.draw_text(24, 140, text, palette.text);
    });
}

app_main!(main);
