//! `rkos-app`: unified framework for EL0 rkos applications.
//!
//! An app supplies one `fn main(app: &mut App)`, registers callbacks, and the
//! framework owns startup, allocator, panic handler, the surface window, the
//! event loop, VFS settings and optional audio.
//!
//! ```ignore
//! fn main(app: &mut App) {
//!     app.window("Demo", 480, 320);
//!     app.on_frame(|surface| {
//!         if let Some(mut fb) = surface.framebuffer() {
//!             fb.fill_rect(10, 10, 100, 60, Palette::dark().accent.to_rgb32());
//!         }
//!     });
//! }
//! rkos_app::app_main!(main);
//! ```
#![cfg_attr(not(test), no_std)]
#![allow(clippy::cast_possible_truncation)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use rkos_audio::Sound;
use rkos_config::Settings;
use rkos_gfx::Framebuffer;
use rkos_surface_client::buffer::SurfaceBuffer;
use rkos_surface_client::client::Client;
use rkos_surface_client::transport::{Error, Transport};
use rkos_surface_client::wire::Event;
use rkos_terminal::Key;
use rkos_theme::Palette;

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub mod audio;
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub mod net;
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub mod runtime;
/// Lock-free SPSC PCM ring (producer: emulator, consumer: audio thread).
pub mod spsc;
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub mod thread;
pub mod vfs;

pub use rkos_config;
pub use rkos_gfx;
pub use rkos_surface_client::{SurfaceBuffer as Surface, Transport as SurfaceTransport};
pub use rkos_surface_client::wire::PointerKind;
pub use rkos_terminal::{Key as AppKey, Vfs};
pub use rkos_theme;
pub use spsc::SpscRing;
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub use thread::JoinHandle;
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub use vfs::ProcessVfs;

/// Pointer event delivered to `on_pointer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerEvent {
    pub x: i32,
    pub y: i32,
    pub buttons: u32,
    pub kind: PointerKind,
}

/// Framework errors. `run_loop` logs and exits with these codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppError {
    Connect,
    Create,
    Protocol,
    NoSurface,
    Vfs,
}

impl AppError {
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Connect => 10,
            Self::Create => 11,
            Self::Protocol => 12,
            Self::NoSurface => 13,
            Self::Vfs => 14,
        }
    }
}

impl From<Error> for AppError {
    fn from(error: Error) -> Self {
        match error {
            Error::Protocol => Self::Protocol,
            Error::NoSurface => Self::NoSurface,
            _ => Self::Connect,
        }
    }
}

/// One unified application.
pub struct App {
    client: Client<Box<dyn Transport>>,
    width: u32,
    height: u32,
    title: String,
    name: String,
    first_frame_logged: bool,
    animated: bool,
    palette: Palette,
    on_key: Option<Box<dyn FnMut(Key)>>,
    on_key_mods: Option<Box<dyn FnMut(Key, u8)>>,
    on_key_event: Option<Box<dyn FnMut(Key, bool)>>,
    on_pointer: Option<Box<dyn FnMut(PointerEvent)>>,
    on_frame: Option<Box<dyn FnMut(&mut SurfaceBuffer)>>,
    created: bool,
    dirty: bool,
    finished: bool,
    error: Option<AppError>,
    settings: Settings,
    settings_path: String,
}

impl App {
    /// Connect to the compositor and prepare a window (no surface yet).
    pub fn connect(
        transport: Box<dyn Transport>,
        name: &str,
        width: u32,
        height: u32,
    ) -> Result<Self, AppError> {
        Self::connect_with_pid(transport, name, 0, width, height)
    }

    /// Like [`App::connect`], with the process PID in `HELLO` so the
    /// compositor can close the windows of a crashed app.
    pub fn connect_with_pid(
        transport: Box<dyn Transport>,
        name: &str,
        pid: u32,
        width: u32,
        height: u32,
    ) -> Result<Self, AppError> {
        let client = Client::connect_with_pid(transport, name, pid).map_err(AppError::from)?;
        Ok(Self {
            client,
            width,
            height,
            title: String::from(name),
            name: String::from(name),
            first_frame_logged: false,
            animated: false,
            palette: Palette::dark(),
            on_key: None,
            on_key_mods: None,
            on_key_event: None,
            on_pointer: None,
            on_frame: None,
            created: false,
            dirty: true,
            finished: false,
            error: None,
            settings: Settings::default(),
            settings_path: String::from(rkos_config::DISK_PATH),
        })
    }

    /// Configure the window. Called from `main`; the surface is created
    /// lazily on the first `step`/`draw`.
    pub fn window(&mut self, title: &str, width: u32, height: u32) {
        self.title = String::from(title);
        self.width = width.max(1);
        self.height = height.max(1);
        if self.created {
            // Recreate only when the requested client size really changed.
            if let Some(config) = self.client.config() {
                if config.width != self.width || config.height != self.height {
                    if self.client.create(self.width, self.height).is_err() {
                        self.error = Some(AppError::Create);
                    }
                }
            }
        }
        self.dirty = true;
    }

    /// Name used in first-frame diagnostics.
    /// Enable continuous redraw/`on_frame` calls (e.g. GameBoy).
    pub fn set_animated(&mut self, animated: bool) {
        self.animated = animated;
        // Animated apps keep blocking event reads: `step` then waits for the
        // compositor's `FRAME_DONE`, which paces the game to the desktop's
        // present rate. The previous non-blocking poll + `pace()` relied on
        // `nanosleep` sleeping 16 ms, but the kernel implements it as a
        // cooperative yield and the process was only rescheduled 40-60 ms
        // later, capping games at ~15 fps.
        if animated {
            let _ = self.client.set_blocking();
        }
    }

    pub fn set_window_title(&mut self, title: &str) {
        self.title.clear();
        self.title.push_str(title);
        let _ = self.client.set_title(title);
    }

    pub fn set_name(&mut self, name: &str) {
        self.name.clear();
        self.name.push_str(name);
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        self.dirty = true;
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn on_key(&mut self, callback: impl FnMut(Key) + 'static) {
        self.on_key = Some(Box::new(callback));
    }

    /// Key callback with the press/release state. Unlike [`App::on_key`] this
    /// also fires on release, which games need for held movement keys.
    pub fn on_key_event(&mut self, callback: impl FnMut(Key, bool) + 'static) {
        self.on_key_event = Some(Box::new(callback));
    }

    /// Key callback with raw modifier bits (Shift=1, Alt=2, Ctrl=4).
    pub fn on_key_mods(&mut self, callback: impl FnMut(Key, u8) + 'static) {
        self.on_key_mods = Some(Box::new(callback));
    }

    pub fn on_pointer(&mut self, callback: impl FnMut(PointerEvent) + 'static) {
        self.on_pointer = Some(Box::new(callback));
    }

    pub fn on_frame(&mut self, callback: impl FnMut(&mut SurfaceBuffer) + 'static) {
        self.on_frame = Some(Box::new(callback));
    }

    /// Current persisted settings (loaded from `/disk/rkos/settings.conf`).
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Settings candidates in persistence order: `/disk` first, then the
    /// writable overlay copy in `/etc`, then `/tmp` as a session fallback.
    pub fn settings_candidates(&self) -> [&'static str; 3] {
        [
            "/disk/rkos/settings.conf",
            "/tmp/rkos/settings.conf",
            "/etc/rkos/settings.default.conf",
        ]
    }

    /// Load settings through the VFS facade (first readable candidate wins).
    pub fn load_settings(&mut self) -> Option<()> {
        for path in self.settings_candidates() {
            if let Some(bytes) = vfs::read_file(path) {
                if let Ok(text) = core::str::from_utf8(&bytes) {
                    self.settings = rkos_config::parse(text);
                    self.settings_path = String::from(path);
                    return Some(());
                }
            }
        }
        None
    }

    /// Persist settings; falls back to `/etc` and `/tmp` when `/disk` is not
    /// mounted. Returns the path that was written.
    pub fn save_settings(&mut self) -> Option<&'static str> {
        let text = rkos_config::to_text(&self.settings);
        for path in self.settings_candidates() {
            if vfs::create_dir("/tmp/rkos").is_err() && path.starts_with("/tmp") {
                // fall through: writing may still fail
            }
            if vfs::write_file(path, text.as_bytes()).is_ok() {
                self.settings_path = String::from(path);
                return Some(path);
            }
        }
        None
    }

    /// Request a redraw on the next step.
    pub fn request_frame(&mut self) {
        self.dirty = true;
    }

    /// Ask the framework loop to stop (e.g. Escape in a dialog app).
    pub fn request_close(&mut self) {
        self.finished = true;
    }

    /// Send one UI sound (no-op without `/dev/snd`).
    pub fn play_sound(&mut self, _sound: Sound) {
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        audio::play(_sound);
    }

    pub fn set_volume(&mut self, volume: u8) {
        self.settings.volume = volume.min(100);
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        audio::set_volume(self.settings.volume);
    }

    fn ensure_surface(&mut self) -> Result<(), AppError> {
        if self.created {
            return Ok(());
        }
        self.client
            .create(self.width, self.height)
            .map_err(AppError::from)?;
        let _ = self.client.set_title(&self.title);
        self.created = true;
        self.dirty = true;
        Ok(())
    }

    /// Poll one event and dispatch callbacks. Returns `false` on CLOSE.
    pub fn step(&mut self) -> bool {
        if self.ensure_surface().is_err() {
            self.error = Some(AppError::Create);
            self.finished = true;
            return false;
        }
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        audio::pump();
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        runtime::trace("app: poll\n");
        let event = match self.client.poll_event() {
            Ok(Some(event)) => {
                #[cfg(all(target_arch = "aarch64", target_os = "none"))]
                {
                    runtime::trace(match &event {
                        Event::Key { .. } => "app: event Key\n",
                        Event::Configure { .. } => "app: event Configure\n",
                        Event::Focus { .. } => "app: event Focus\n",
                        Event::FrameDone { .. } => "app: event FrameDone\n",
                        Event::Close { .. } => "app: event Close\n",
                        _ => "app: event Other\n",
                    });
                }
                event
            }
            Ok(None) => {
                if self.dirty {
                    self.frame();
                }
                return !self.finished;
            }
            Err(error) => {
                self.error = Some(error.into());
                self.finished = true;
                return false;
            }
        };
        match event {
            Event::Key {
                code, pressed, mods, ..
            } => {
                #[cfg(all(target_arch = "aarch64", target_os = "none"))]
                runtime::trace(if pressed { "app: key pressed\n" } else { "app: key released\n" });
                if let Some(key) = key_from_code(code, mods) {
                    if pressed {
                        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
                        runtime::trace("app: on_key\n");
                        if let Some(callback) = self.on_key.as_mut() {
                            callback(key);
                        }
                        if let Some(callback) = self.on_key_mods.as_mut() {
                            callback(key, mods);
                        }
                    }
                    if let Some(callback) = self.on_key_event.as_mut() {
                        callback(key, pressed);
                    }
                    self.dirty = true;
                }
            }
            Event::Pointer {
                x,
                y,
                buttons,
                kind,
                ..
            } => {
                let event = PointerEvent {
                    x,
                    y,
                    buttons,
                    kind,
                };
                if let Some(callback) = self.on_pointer.as_mut() {
                    callback(event);
                }
                self.dirty = true;
            }
            Event::Configure { .. } => {
                self.dirty = true;
            }
            Event::Focus { focused, .. } if focused => {
                self.dirty = true;
            }
            Event::Close { .. } => {
                self.finished = true;
                return false;
            }
            Event::FrameDone { .. } => {
                // The committed frame is done; do not commit again here.
            }
            _ => {}
        }
        if self.dirty || self.animated {
            self.frame();
        }
        !self.finished
    }

    /// Render the callback into the shm buffer, damage and commit.
    pub fn frame(&mut self) {
        if !self.created {
            return;
        }
        let mut callback = match self.on_frame.take() {
            Some(callback) => callback,
            None => {
                self.dirty = false;
                return;
            }
        };
        if let Ok(mut buffer) = self.client.buffer() {
            if let Some(mut framebuffer) = buffer.framebuffer() {
                framebuffer.clear(self.palette.window);
                callback(&mut buffer);
            }
            self.client
                .damage(0, 0, self.width as i32, self.height as i32);
            if !self.client.frame_pending() {
                let _ = self.client.commit();
            }
        } else {
            self.error = Some(AppError::NoSurface);
        }
        self.on_frame = Some(callback);
        self.dirty = false;
    }

    /// Run until CLOSE/error. Returns the exit code.
    pub fn run_loop(&mut self) -> i32 {
        if self.ensure_surface().is_err() {
            self.error = Some(AppError::Create);
        }
        self.frame();
        while !self.finished {
            let keep_going = self.step();
            // Animated apps are paced by the compositor's `FRAME_DONE` (their
            // `poll_event` blocks); only idle/event-driven apps need the
            // cooperative sleep here.
            #[cfg(all(target_arch = "aarch64", target_os = "none"))]
            if !self.animated {
                runtime::pace();
            }
            if !keep_going {
                break;
            }
        }
        match self.error {
            Some(error) => error.exit_code(),
            None => 0,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn error(&self) -> Option<AppError> {
        self.error
    }

    /// Raw framebuffer view for apps that do not use `on_frame`.
    pub fn with_surface(&mut self, f: impl FnOnce(&mut SurfaceBuffer)) -> bool {
        if let Ok(mut buffer) = self.client.buffer() {
            f(&mut buffer);
            self.client
                .damage(0, 0, self.width as i32, self.height as i32);
            if !self.client.frame_pending() {
                let _ = self.client.commit();
            }
            return true;
        }
        false
    }

    pub fn client(&mut self) -> &mut Client<Box<dyn Transport>> {
        &mut self.client
    }
}

/// Linux keycode -> terminal key, including the DE's `0x8000|char` extension.
pub fn key_from_code(code: u16, mods: u8) -> Option<Key> {
    if code & 0x8000 != 0 {
        return match code {
            0x8003 => Some(Key::Interrupt),
            0x800c => Some(Key::CtrlL),
            0x800d => Some(Key::CtrlD),
            _ => char::from_u32((code & 0x7fff) as u32).map(Key::Char),
        };
    }
    if mods & 0x04 != 0 {
        match code {
            46 => return Some(Key::Interrupt),
            38 => return Some(Key::CtrlL),
            32 => return Some(Key::CtrlD),
            _ => {}
        }
    }
    Some(match code {
        1 => Key::Escape,
        28 => Key::Enter,
        14 => Key::Backspace,
        15 => Key::Tab,
        103 => Key::Up,
        108 => Key::Down,
        105 => Key::Left,
        106 => Key::Right,
        102 => Key::Home,
        107 => Key::End,
        104 => Key::PageUp,
        109 => Key::PageDown,
        111 => Key::Delete,
        57 => Key::Char(' '),
        16..=25 => Key::Char(*b"qwertyuiop".get((code - 16) as usize).unwrap_or(&b'?') as char),
        30..=38 => Key::Char(*b"asdfghjkl".get((code - 30) as usize).unwrap_or(&b'?') as char),
        44..=50 => Key::Char(*b"zxcvbnm".get((code - 44) as usize).unwrap_or(&b'?') as char),
        2..=11 => Key::Char(match code {
            2 => '1',
            3 => '2',
            4 => '3',
            5 => '4',
            6 => '5',
            7 => '6',
            8 => '7',
            9 => '8',
            10 => '9',
            _ => '0',
        }),
        12 => Key::Char('-'),
        13 => Key::Char('='),
        51 => Key::Char(','),
        52 => Key::Char('.'),
        98 => Key::Char('/'),
        39 => Key::Char(';'),
        40 => Key::Char('\''),
        41 => Key::Char('`'),
        43 => Key::Char('\\'),
        _ => return None,
    })
}

/// Native entry point used by the template.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn native_start(main: fn(&mut App)) -> ! {
    runtime::start(main)
}

/// Declare the process entry point:
/// `rkos_app::app_main!(main);`
#[macro_export]
macro_rules! app_main {
    ($main:ident) => {
        #[no_mangle]
        pub extern "C" fn _start() -> ! {
            $crate::native_start($main)
        }
    };
}

/// Keep `Framebuffer`/`Vec` imports available to generated apps.
#[allow(dead_code)]
fn _types(_: Framebuffer, _: Vec<u8>) {}
