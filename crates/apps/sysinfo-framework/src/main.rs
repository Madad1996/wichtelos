#![no_std]
#![no_main]

extern crate alloc;

use alloc::rc::Rc;
use core::cell::RefCell;

use rkos_app::rkos_theme::Palette;
use rkos_app::{app_main, App};
use rkos_app_sysinfo::SysInfoApp;

fn main(app: &mut App) {
    app.window("Sysinfo", 620, 380);
    let state = Rc::new(RefCell::new(SysInfoApp::new()));
    let frame = Rc::clone(&state);
    app.on_frame(move |surface| {
        let mut app = frame.borrow_mut();
        let mut fb = match surface.framebuffer() {
            Some(fb) => fb,
            None => return,
        };
        rkos_de::app::App::draw(
            &mut *app,
            &mut fb,
            rkos_de::app::Rect::new(0, 0, 620, 380),
            &Palette::dark(),
        );
    });
}

app_main!(main);
