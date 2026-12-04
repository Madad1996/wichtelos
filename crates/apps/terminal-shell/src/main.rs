//! `terminal.elf` as an EL0 process: surface-client window + VFS shell.
#![no_std]
#![no_main]

extern crate alloc;

use core::sync::atomic::{AtomicUsize, Ordering};

use rkos_app_terminal::TerminalApp;
use rkos_de::app::{App, Rect};
use rkos_de::theme::Palette;
use rkos_surface_client::unix::UnixTransport;
use rkos_surface_client::wire::Event;
use rkos_surface_client::Client;
use rkos_terminal::ShellContext;

use rkos_terminal_shell::{key_from_code, ProcessVfs};

static VFS: ProcessVfs = ProcessVfs;

const SOCKET: &str = "/run/de.sock";
const WIDTH: u32 = 720;
const HEIGHT: u32 = 420;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    run()
}

fn draw(app: &mut TerminalApp, client: &mut Client<UnixTransport>, palette: &Palette) {
    let config = match client.config() {
        Some(config) => config,
        None => return,
    };
    if let Ok(mut surface) = client.buffer() {
        if let Some(mut framebuffer) = surface.framebuffer() {
            let rect = Rect::new(0, 0, config.width as i32, config.height as i32);
            app.draw(&mut framebuffer, rect, palette);
        }
    }
    client.damage(0, 0, config.width as i32, config.height as i32);
    let _ = client.commit();
}

fn run() -> ! {
    let transport = match UnixTransport::connect(SOCKET) {
        Ok(transport) => transport,
        Err(_) => rkos_terminal_shell::sys::exit(1),
    };
    let mut client =
        match Client::connect_with_pid(transport, "terminal", rkos_terminal_shell::sys::getpid()) {
            Ok(client) => client,
            Err(_) => rkos_terminal_shell::sys::exit(2),
        };
    rkos_terminal_shell::sys::log("terminal: create\n");
    if let Err(error) = client.create(WIDTH, HEIGHT) {
        rkos_terminal_shell::sys::log("terminal: create failed\n");
        rkos_terminal_shell::sys::exit(30 + error as i32);
    }
    rkos_terminal_shell::sys::log("terminal: created\n");
    let _ = client.set_title("Terminal");

    let mut ctx = ShellContext::new_process(&VFS);
    ctx.version = "0.2.0 (userland)";
    ctx.exec = Some(&rkos_terminal_shell::PROCESS_EXEC);
    ctx.reboot = Some(rkos_terminal_shell::reboot);
    ctx.ping = Some(rkos_terminal_shell::ping);
    let mut app = TerminalApp::new(ctx);
    let palette = Palette::dark();
    draw(&mut app, &mut client, &palette);

    loop {
        let event = match client.poll_event() {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(_) => rkos_terminal_shell::sys::exit(4),
        };
        match event {
            Event::Key {
                code,
                pressed,
                mods,
                ..
            } if pressed => {
                if let Some(key) = key_from_code(code, mods) {
                    app.feed_key(key);
                    draw(&mut app, &mut client, &palette);
                }
            }
            Event::Configure { .. } => {
                draw(&mut app, &mut client, &palette);
            }
            Event::Focus { focused, .. } if focused => {
                draw(&mut app, &mut client, &palette);
            }
            Event::Close { .. } => {
                let _ = client.destroy();
                rkos_terminal_shell::sys::exit(0);
            }
            _ => {}
        }
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    rkos_terminal_shell::sys::exit(127)
}

#[global_allocator]
static ALLOC: Bump = Bump::new();

struct Bump {
    next: AtomicUsize,
}

const HEAP_SIZE: usize = 16 * 1024 * 1024;
static mut HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];

impl Bump {
    const fn new() -> Self {
        Self {
            next: AtomicUsize::new(0),
        }
    }
}

unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of!(HEAP) as usize;
        let align = layout.align().max(1);
        let mut current = self.next.load(Ordering::Relaxed);
        loop {
            let aligned = (current + align - 1) & !(align - 1);
            let end = aligned.saturating_add(layout.size());
            if end > HEAP_SIZE {
                return core::ptr::null_mut();
            }
            match self.next.compare_exchange_weak(
                current,
                end,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return (base + aligned) as *mut u8,
                Err(actual) => current = actual,
            }
        }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: core::alloc::Layout) {}
}
