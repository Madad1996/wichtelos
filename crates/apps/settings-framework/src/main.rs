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

fn log(text: &str) {
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    unsafe {
        core::arch::asm!("svc #0", in("x8") 64u64, inlateout("x0") 2u64 => _, in("x1") text.as_ptr() as u64, in("x2") text.len() as u64, options(nostack));
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    let _ = text;
}

fn main(app: &mut App) {
    app.set_name("settings");
    app.window("Einstellungen", 620, 510);
    let mut settings = SettingsApp::with_mounts(&rkos_app::vfs::ROOT_MOUNTS);
    if app.load_settings().is_some() {
        settings.set_config(app.settings().clone());
    }
    let app_state = Rc::new(RefCell::new(settings));
    let frame_state = Rc::clone(&app_state);
    app.on_frame(move |surface| {
        log("settings: frame\n");
        frame_state
            .borrow_mut()
            .render(surface, &Palette::dark());
    });
    app.on_key(move |key| {
        log(match key { AppKey::Down => "settings: key Down\n", AppKey::Up => "settings: key Up\n", AppKey::Left => "settings: key Left\n", AppKey::Right => "settings: key Right\n", AppKey::Enter => "settings: key Enter\n", AppKey::Char('s') | AppKey::Char('S') => "settings: key S\n", _ => "settings: key other\n" });
        if matches!(key, AppKey::Tab | AppKey::F(_) | AppKey::Unknown) {
            return;
        }
        // `S` persists the settings. `/disk` may not be mounted yet, so fall
        // back to the writable overlay in `/etc` and then `/tmp`.
        if matches!(key, AppKey::Char('s') | AppKey::Char('S')) {
            let mut state = app_state.borrow_mut();
            let text = rkos_app::rkos_config::to_text(state.config());
            let mkdir = rkos_app::vfs::create_dir("/tmp/rkos");
            log(&alloc::format!("settings: mkdir tmp={mkdir:?}\n"));
            for path in ["/disk/rkos/settings.conf", "/tmp/rkos/settings.conf"] {
                let result = rkos_app::vfs::write_file(path, text.as_bytes());
                log(&alloc::format!("settings: write {path} -> {result:?}\n"));
                if result.is_ok() {
                    state.set_status(true, alloc::format!("Gespeichert: {path}"));
                    return;
                }
            }
            state.set_status(false, alloc::string::String::from("Fehler: Speichern fehlgeschlagen"));
            return;
        }
        app_state.borrow_mut().key(key);
    });
}

app_main!(main);
