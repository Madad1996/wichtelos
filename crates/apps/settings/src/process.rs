//! Settings as a framework process (`settings.elf`).
#![no_std]
#![no_main]

extern crate alloc;

use alloc::rc::Rc;
use core::cell::RefCell;

use rkos_app::{app_main, App, AppKey};
use rkos_app::rkos_theme::Palette;
use rkos_de::app::App as _;
use rkos_app_settings::SettingsApp;

fn main(app: &mut App) {
    app.window("Einstellungen", 620, 510);
    let mut settings = SettingsApp::with_mounts(&rkos_app::vfs::ROOT_MOUNTS);
    if app.load_settings().is_some() {
        settings.set_config(app.settings().clone());
    }
    let app_state = Rc::new(RefCell::new(settings));
    let frame_state = Rc::clone(&app_state);
    app.on_frame(move |surface| {
        frame_state
            .borrow_mut()
            .render(surface, &Palette::dark());
    });
    app.on_key(move |key| {
        if matches!(key, AppKey::Tab | AppKey::F(_) | AppKey::Unknown) {
            return;
        }
        app_state.borrow_mut().key(key);
    });
}

app_main!(main);
