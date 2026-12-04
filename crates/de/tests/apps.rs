//! App-contract integration tests for `rkos-de`.
//!
//! The real desktop apps moved to `crates/apps/{terminal,sysinfo,files}` (they
//! are linked into the kernel as a fallback and loaded as ELF images
//! otherwise). These tests therefore exercise the `App` trait / window-manager
//! wiring with mock apps instead of depending on the app crates.

use rkos_de::app::{App, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_de::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

struct MockApp {
    title: &'static str,
    size: (i32, i32),
    draws: usize,
    keys: Vec<Key>,
    close_on: Option<Key>,
    resized_to: Option<(i32, i32)>,
}

impl MockApp {
    fn new(title: &'static str) -> Self {
        Self {
            title,
            size: (320, 200),
            draws: 0,
            keys: Vec::new(),
            close_on: None,
            resized_to: None,
        }
    }
}

impl App for MockApp {
    fn title(&self) -> &str {
        self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        self.draws += 1;
        fb.fill_rect(rect.x, rect.y, rect.w, rect.h, palette.window);
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        self.keys.push(key);
        if self.close_on == Some(key) {
            KeyOutcome::Close
        } else {
            KeyOutcome::Handled
        }
    }

    fn resize(&mut self, width: i32, height: i32) {
        self.resized_to = Some((width, height));
    }
}

fn offscreen(width: usize, height: usize) -> (Vec<u32>, Framebuffer) {
    let mut pixels = vec![0u32; width * height];
    let ptr = pixels.as_mut_ptr() as *mut u8;
    // SAFETY: `pixels` outlives the framebuffer in every caller (returned
    // together); it is 4-byte aligned and width * height u32s large.
    let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
        .expect("valid offscreen framebuffer");
    (pixels, fb)
}

#[test]
fn window_manager_drives_a_mock_app() {
    let (_pixels, mut fb) = offscreen(640, 480);
    let mut desktop = Desktop::new();
    desktop.set_screen_size(640, 480);
    let id = desktop.open_boxed(Box::new(MockApp::new("mock")));
    desktop.maximize(id);

    assert_eq!(desktop.window_count(), 1);
    assert_eq!(desktop.focused_id(), Some(id));
    assert_eq!(desktop.window(id).map(|w| w.app.title()), Some("mock"));

    desktop.render(&mut fb);
    let window = desktop.window(id).expect("window exists");
    let client = window.client_rect();
    assert!(client.w > 0 && client.h > 0);
    assert!(
        fb.get_pixel(client.x + 1, client.y + 1)
            .is_some_and(|c| c != Color::BLACK),
        "mock app did not paint its client area"
    );
}

#[test]
fn keys_are_routed_to_the_focused_app() {
    let mut desktop = Desktop::new();
    let id = desktop.open_boxed(Box::new(MockApp::new("keys")));
    assert!(desktop.handle_key(Key::Char('x')));
    assert!(desktop.handle_key(Key::Enter));
    let window = desktop.window(id).expect("window exists");
    assert_eq!(
        window.app.title(),
        "keys",
        "the keyed app must still be the window's app"
    );

    // Closing through the app outcome removes the window.
    let mut close = MockApp::new("closing");
    close.close_on = Some(Key::Escape);
    let close_id = desktop.open_boxed(Box::new(close));
    assert_eq!(desktop.focused_id(), Some(close_id));
    assert!(desktop.handle_key(Key::Escape));
    assert!(desktop.window(close_id).is_none(), "window was not closed");
}

#[test]
fn ignoring_an_app_leaves_the_key_to_the_window_manager() {
    struct Ignoring;
    impl App for Ignoring {
        fn title(&self) -> &str {
            "ignoring"
        }
        fn draw(&mut self, _fb: &mut Framebuffer, _rect: Rect, _palette: &Palette) {}
        fn key(&mut self, _key: Key) -> KeyOutcome {
            KeyOutcome::Ignored
        }
    }

    let mut desktop = Desktop::new();
    let first = desktop.open_boxed(Box::new(MockApp::new("other")));
    let second = desktop.open_boxed(Box::new(Ignoring));
    assert_eq!(desktop.focused_id(), Some(second));
    // Tab is a WM shortcut when the app ignores it: focus moves to the other
    // window, so the WM reports a redraw.
    assert!(desktop.handle_key(Key::Tab));
    assert_eq!(desktop.focused_id(), Some(first));
}

#[test]
fn maximize_and_restore_resize_the_app_client() {
    let (mut pixels, mut fb) = offscreen(800, 600);
    for pixel in pixels.iter_mut() {
        *pixel = 0;
    }
    let mut desktop = Desktop::new();
    desktop.set_screen_size(800, 600);
    let id = desktop.open_boxed(Box::new(MockApp::new("resize")));
    desktop.maximize(id);
    let max_rect = desktop.window(id).unwrap().client_rect();
    assert!(desktop.window(id).unwrap().is_maximized());
    desktop.render(&mut fb);
    // Restoring via the title bar button rectangle keeps the app drawable.
    let restore = desktop.window(id).unwrap().maximize_button_rect();
    assert!(desktop.click(restore.x + 1, restore.y + 1));
    let restored = desktop.window(id).unwrap().client_rect();
    assert!(!desktop.window(id).unwrap().is_maximized());
    assert!(restored.w != max_rect.w || restored.h != max_rect.h);
    desktop.render(&mut fb);
}
