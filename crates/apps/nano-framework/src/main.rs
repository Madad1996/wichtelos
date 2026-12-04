#![no_std]
#![no_main]
extern crate alloc;

use alloc::rc::Rc;
use core::cell::RefCell;

use rkos_app::rkos_theme::Palette;
use rkos_app::{app_main, App, AppKey};
use rkos_app_nano::NanoApp;
use rkos_de::app::App as _;

fn main(app: &mut App) {
    app.window("Editor", 820, 520);
    let state = Rc::new(RefCell::new(NanoApp::new()));
    let frame = Rc::clone(&state);
    app.on_frame(move |surface| {
        let Some(mut fb) = surface.framebuffer() else { return; };
        let mut nano = frame.borrow_mut();
        rkos_de::app::App::draw(&mut *nano, &mut fb, rkos_de::app::Rect::new(0, 0, 820, 520), &Palette::dark());
    });
    let keys = Rc::clone(&state);
    app.on_key(move |key: AppKey| {
        rkos_de::app::App::key(&mut *keys.borrow_mut(), key);
    });
}

app_main!(main);
