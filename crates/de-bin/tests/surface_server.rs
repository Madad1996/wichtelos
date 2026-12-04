//! Surface server core: windows for foreign buffers, configure/focus events.

use rkos_de::app::{App, Rect};
use rkos_de::wm::Desktop;
use rkos_de_bin::surface_server::SurfaceServer;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_surface::wire::{Event, Rect as SurfaceRect};
use rkos_surface::Buffer;

struct Offscreen {
    backing: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize) -> Self {
        let mut backing = vec![0u32; width * height];
        let ptr = backing.as_mut_ptr() as *mut u8;
        // SAFETY: the Vec owns width*height u32 and outlives the framebuffer.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid geometry");
        Self { backing, fb }
    }

    fn pixel(&self, x: i32, y: i32) -> Color {
        self.fb.get_pixel(x, y).expect("inside")
    }
}

fn setup() -> (Desktop, SurfaceServer) {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    (de, SurfaceServer::new((1024, 768)))
}

fn red_surface(width: u32, height: u32) -> Vec<u32> {
    vec![Color::hex(0xff0000).to_rgb32(); (width * height) as usize]
}

#[test]
fn create_opens_a_de_window() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    let window = server.window_for(1).expect("window");
    let client = de.window(window).unwrap().client_rect();
    assert_eq!((client.w, client.h), (200, 120));
    assert_eq!(server.registry().len(), 1);
    // Duplicate id is ignored (no second window).
    assert!(!server.create(&mut de, 1, 200, 120));
    assert_eq!(de.window_count(), 1);
}

#[test]
fn attach_damage_commit_shows_the_foreign_pixels() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.attach_owned(
        1,
        Buffer {
            fd: 0,
            offset: 0,
            stride: 800,
            size: 96_000
        },
        red_surface(200, 120),
    ));
    assert!(server.damage(1, SurfaceRect::new(0, 0, 200, 120)));
    assert!(server.commit(1));
    assert!(server.sync(&mut de));

    let window = server.window_for(1).unwrap();
    let client = de.window(window).unwrap().client_rect();
    let mut off = Offscreen::new(1024, 768);
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.pixel(client.x + 5, client.y + 5), Color::hex(0xff0000));
    // The bottom-right corner holds the resize grip, so sample above it.
    assert_eq!(
        off.pixel(client.right() - 40, client.bottom() - 40),
        Color::hex(0xff0000)
    );

    let events = server.take_events();
    assert!(events
        .iter()
        .any(|(_, event)| matches!(event, Event::FrameDone { id } if *id == 1)));
}

#[test]
fn destroy_closes_the_window() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert_eq!(de.window_count(), 1);
    assert!(server.destroy(&mut de, 1));
    assert_eq!(de.window_count(), 0);
    assert!(server.registry().is_empty());
    assert!(!server.destroy(&mut de, 1));
}

#[test]
fn resizing_the_window_sends_configure() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    server.take_events();
    let window = server.window_for(1).unwrap();
    let rect = de.window(window).unwrap().rect;
    de.set_window_rect(window, Rect::new(rect.x, rect.y, rect.w + 100, rect.h + 40));
    assert!(server.sync(&mut de));
    let events = server.take_events();
    let configure = events
        .iter()
        .find_map(|(id, event)| match event {
            Event::Configure { width, height, .. } if *id == 1 => Some((*width, *height)),
            _ => None,
        })
        .expect("configure event");
    assert_eq!(configure, (300, 160));
}

#[test]
fn focus_changes_produce_focus_events_and_pointer_hit_testing() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.create(&mut de, 2, 200, 120));
    assert!(server.sync(&mut de));
    let events = server.take_events();
    assert!(events.iter().any(|(_, event)| matches!(
        event,
        Event::Focus {
            id: 2,
            focused: true
        }
    )));
    let window = server.window_for(2).unwrap();
    let rect = de.window(window).unwrap().client_rect();
    assert_eq!(server.surface_at(rect.x + 5, rect.y + 5), Some(2));
}

#[test]
fn pointer_moves_are_local_and_enter_leave_follow_the_hover() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.create(&mut de, 2, 200, 120));
    server.take_events();
    let first = server.placement_of(1).unwrap();
    let second = server.placement_of(2).unwrap();

    let delivery = server
        .pointer_move(&de, first.x + 10, first.y + 10)
        .expect("surface 1 under the pointer");
    assert_eq!((delivery.0, delivery.1, delivery.2), (1, 10, 10));
    let events = server.take_events();
    assert!(
        events.iter().any(|(id, event)| *id == 1
            && matches!(
                event,
                Event::Pointer {
                    kind: 1,
                    x: 10,
                    y: 10,
                    ..
                }
            )),
        "ENTER with local coordinates: {events:?}"
    );
    assert!(
        events.iter().any(|(id, event)| *id == 1
            && matches!(
                event,
                Event::Pointer {
                    kind: 0,
                    x: 10,
                    y: 10,
                    ..
                }
            )),
        "MOVE with local coordinates: {events:?}"
    );

    server
        .pointer_move(&de, second.x + 5, second.y + 7)
        .expect("surface 2 under the pointer");
    let events = server.take_events();
    assert!(
        events
            .iter()
            .any(|(id, event)| *id == 1 && matches!(event, Event::Pointer { kind: 2, .. })),
        "LEAVE for the old surface: {events:?}"
    );
    assert!(
        events.iter().any(|(id, event)| *id == 2
            && matches!(
                event,
                Event::Pointer {
                    kind: 1,
                    x: 5,
                    y: 7,
                    ..
                }
            )),
        "ENTER for the new surface: {events:?}"
    );
    assert!(
        events.iter().any(|(id, event)| *id == 2
            && matches!(
                event,
                Event::Pointer {
                    kind: 0,
                    x: 5,
                    y: 7,
                    ..
                }
            )),
        "MOVE for the new surface: {events:?}"
    );

    // Moving off every surface sends LEAVE and no MOVE.
    server.pointer_move(&de, 1000, 700);
    let events = server.take_events();
    assert!(
        events
            .iter()
            .any(|(id, event)| *id == 2 && matches!(event, Event::Pointer { kind: 2, .. })),
        "LEAVE when leaving the surface: {events:?}"
    );
}

#[test]
fn pointer_hit_testing_uses_the_window_z_order() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.create(&mut de, 2, 200, 120));
    let first = de.window(server.window_for(1).unwrap()).unwrap().rect;
    let second = server.window_for(2).unwrap();
    // Put window 2 exactly over window 1; it is the focused/topmost window.
    de.set_window_rect(second, first);
    de.focus(second);
    server.sync(&mut de);
    let placement = server.placement_of(2).unwrap();
    assert_eq!(
        server.surface_at_on(&de, placement.x + 5, placement.y + 5),
        Some(2)
    );
}

#[test]
fn button_events_carry_the_bitmask_and_focus_the_surface() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    let placement = server.placement_of(1).unwrap();
    let (x, y) = (placement.x + 10, placement.y + 10);
    server.pointer_move(&de, x, y);
    server.take_events();

    let buttons = |server: &mut SurfaceServer| -> u32 {
        server
            .take_events()
            .into_iter()
            .find_map(|(id, event)| match event {
                Event::Pointer {
                    id: 1,
                    buttons,
                    kind: 3,
                    ..
                } if id == 1 => Some(buttons),
                _ => None,
            })
            .expect("button event")
    };

    assert!(server.pointer_move(&de, x, y).is_some(), "move delivery");
    server.take_events();
    assert!(server.pointer_button(&mut de, x, y, 0, true).is_some());
    assert_eq!(buttons(&mut server), 1, "left");
    assert_eq!(de.focused_id(), server.window_for(1));
    assert!(server.pointer_button(&mut de, x, y, 1, true).is_some());
    assert_eq!(buttons(&mut server), 3, "left + right");
    assert!(server.pointer_button(&mut de, x, y, 2, true).is_some());
    assert_eq!(buttons(&mut server), 7, "left + right + middle");
    assert!(server.pointer_button(&mut de, x, y, 0, false).is_some());
    assert_eq!(buttons(&mut server), 6, "right + middle");
    assert!(server.pointer_button(&mut de, x, y, 1, false).is_some());
    assert_eq!(buttons(&mut server), 4, "middle");
    assert!(server.pointer_button(&mut de, x, y, 2, false).is_some());
    assert_eq!(buttons(&mut server), 0, "none");
}

#[test]
fn wheel_events_carry_the_signed_delta() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    let placement = server.placement_of(1).unwrap();
    let (x, y) = (placement.x + 10, placement.y + 10);
    server.pointer_move(&de, x, y);
    server.take_events();
    let delivery = server.pointer_wheel(&de, x, y, -1).expect("wheel delivery");
    assert_eq!((delivery.0, delivery.3), (1, 4));
    let events = server.take_events();
    assert!(
        events.iter().any(|(id, event)| *id == 1
            && matches!(
                event,
                Event::Pointer { kind: 4, buttons, x: 10, y: 10, .. } if *buttons == (-1i32) as u32
            )),
        "wheel delta in `buttons`: {events:?}"
    );
}

#[test]
fn keys_use_the_documented_wire_encoding() {
    use rkos_de_bin::surface_server::{key_code, key_mods};
    use rkos_surface::wire::{MOD_CTRL, MOD_SHIFT};
    use rkos_terminal::Key;

    for (key, code) in [
        (Key::Char('h'), 0x8000 | b'h' as u16),
        (Key::Char('/'), 0x8000 | b'/' as u16),
        (Key::Enter, 28),
        (Key::Backspace, 14),
        (Key::Tab, 15),
        (Key::Escape, 1),
        (Key::Up, 103),
        (Key::Down, 108),
        (Key::Left, 105),
        (Key::Right, 106),
        (Key::Home, 102),
        (Key::End, 107),
        (Key::Delete, 111),
        (Key::F(1), 59),
        (Key::F(12), 88),
    ] {
        assert_eq!(key_code(key), Some(code), "{key:?}");
    }
    assert_eq!(key_mods(Key::Char('h')), 0);
    assert_eq!(key_mods(Key::Char('H')), MOD_SHIFT);
    assert_eq!(key_mods(Key::Char('!')), MOD_SHIFT);
    assert_eq!(key_mods(Key::Interrupt), MOD_CTRL);
    assert_eq!(key_mods(Key::CtrlD), MOD_CTRL);
    assert_eq!(key_mods(Key::Enter), 0);
}

#[test]
fn focused_surface_receives_keys_with_the_wire_id() {
    use rkos_terminal::Key;

    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.create(&mut de, 2, 200, 120));
    server.sync(&mut de);
    server.take_events();
    // The WM forwards a key to the focused app; surface 2 is focused.
    de.focused_window_mut().unwrap().app.key(Key::Char('h'));
    de.focused_window_mut().unwrap().app.key(Key::Enter);
    let last = server.deliver_keys(&de).expect("keys delivered");
    assert_eq!(last, (2, 28, 0));
    let events = server.take_events();
    assert!(
        events.iter().any(|(id, event)| *id == 2
            && matches!(
                event,
                Event::Key {
                    id: 2,
                    code: 0x8068,
                    pressed: true,
                    mods: 0
                }
            )),
        "KEY for surface 2: {events:?}"
    );
    assert!(
        events.iter().any(|(id, event)| *id == 2
            && matches!(
                event,
                Event::Key {
                    id: 2,
                    code: 28,
                    pressed: true,
                    mods: 0
                }
            )),
        "ENTER for surface 2: {events:?}"
    );
}

#[test]
fn global_surface_ids_are_localized_for_the_client() {
    use rkos_de_bin::surface_server::{client_and_wire, localize_event};

    assert_eq!(client_and_wire(1001), (1, 1));
    assert_eq!(client_and_wire(5001), (5, 1));
    let event = localize_event(
        1,
        Event::Pointer {
            id: 1001,
            x: 7,
            y: 8,
            buttons: 1,
            kind: 3,
        },
    );
    assert_eq!(
        event,
        Event::Pointer {
            id: 1,
            x: 7,
            y: 8,
            buttons: 1,
            kind: 3,
        }
    );
}

#[test]
fn click_focuses_the_clicked_surface_and_keys_follow() {
    use rkos_terminal::Key;

    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.create(&mut de, 2, 200, 120));
    server.sync(&mut de);
    assert_eq!(de.focused_id(), server.window_for(2));
    let first = server.placement_of(1).unwrap();
    let (x, y) = (first.x + 20, first.y + 20);
    server.pointer_move(&de, x, y);
    server.pointer_button(&mut de, x, y, 0, true);
    // A click in the client area moves keyboard focus to that surface.
    assert_eq!(de.focused_id(), server.window_for(1));
    de.focused_window_mut().unwrap().app.key(Key::Char('h'));
    assert_eq!(server.deliver_keys(&de), Some((1, 0x8068, 0)));
}

#[test]
fn surface_pixels_are_clipped_to_the_window_client_rect() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.attach_owned(
        1,
        Buffer {
            fd: 0,
            offset: 0,
            stride: 800,
            size: 96_000
        },
        red_surface(200, 120),
    ));
    let window = server.window_for(1).unwrap();
    let rect = de.window(window).unwrap().rect;
    de.set_window_rect(window, Rect::new(rect.x, rect.y, 120, 100));
    server.sync(&mut de);
    let client = de.window(window).unwrap().client_rect();
    assert!(
        client.w < 200 && client.h < 120,
        "window shrank: {client:?}"
    );

    let mut off = Offscreen::new(1024, 768);
    de.render_with_cursor(&mut off.fb);
    assert_eq!(
        off.pixel(client.x + 10, client.y + 10),
        Color::hex(0xff0000)
    );
    // The surface buffer is still 200x120, but nothing outside the client
    // rect may be painted over the neighbouring windows/desktop.
    assert_ne!(
        off.pixel(client.x + 150, client.y + 50),
        Color::hex(0xff0000)
    );
}

#[test]
fn client_without_hello_gets_an_explicit_placeholder_title() {
    let (mut de, mut server) = setup();
    // No `set_client_name` at all: a client that connects but dies before
    // HELLO must not leave a permanently generic "app" window.
    assert!(server.create(&mut de, 1001, 180, 90));
    let window = server.window_for(1001).expect("window");
    assert_eq!(de.window(window).unwrap().app.title(), "unbenannt");
}

#[test]
fn app_framework_placeholder_name_is_not_a_permanent_title() {
    let (mut de, mut server) = setup();
    // The app framework connects as "app" before it knows the real title.
    server.set_client_name(1, "app");
    server.set_client_pid(1, 77);
    assert!(server.create(&mut de, 1001, 180, 90));
    let window = server.window_for(1001).expect("window");
    assert_eq!(de.window(window).unwrap().app.title(), "unbenannt");

    // The first frame carries the real title (SET_TITLE after CREATE).
    assert!(server.set_title(&mut de, 1001, "Einstellungen"));
    assert_eq!(de.window(window).unwrap().app.title(), "Einstellungen");
}

#[test]
fn close_pid_closes_only_that_clients_windows() {
    let (mut de, mut server) = setup();
    server.set_client_name(1, "settings");
    server.set_client_pid(1, 4242);
    server.set_client_name(2, "terminal");
    server.set_client_pid(2, 4343);
    assert!(server.create(&mut de, 1001, 180, 90));
    assert!(server.create(&mut de, 2001, 180, 90));
    assert_eq!(de.window_count(), 2);

    // The settings process dies: its window disappears, the terminal stays.
    let clients = server.close_pid(&mut de, 4242);
    assert_eq!(clients, vec![1]);
    assert_eq!(de.window_count(), 1);
    assert_eq!(server.registry().len(), 1);
    assert!(server.window_for(1001).is_none());
    assert!(server.window_for(2001).is_some());

    // Unknown PIDs are a no-op (no accidental mass close).
    assert!(server.close_pid(&mut de, 9999).is_empty());
    assert_eq!(de.window_count(), 1);
}

#[test]
fn close_client_closes_every_window_of_one_connection() {
    let (mut de, mut server) = setup();
    server.set_client_pid(3, 5555);
    assert!(server.create(&mut de, 3001, 180, 90));
    assert!(server.create(&mut de, 3002, 180, 90));
    assert_eq!(de.window_count(), 2);
    assert!(server.close_client(&mut de, 3));
    assert_eq!(de.window_count(), 0);
    assert_eq!(server.registry().len(), 0);
    // The PID mapping is gone with the client.
    assert!(server.close_pid(&mut de, 5555).is_empty());
}

#[test]
fn frame_done_counters_are_tracked_per_client() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 2001, 160, 144));
    assert!(server.attach_owned(
        2001,
        Buffer {
            fd: 0,
            offset: 0,
            stride: 640,
            size: 160 * 144 * 4,
        },
        red_surface(160, 144),
    ));
    server.set_client_name(2, "gb");
    for _ in 0..3 {
        assert!(server.commit(2001));
    }
    assert_eq!(server.frames_for(2), 3);
    assert_eq!(server.surface_count(), 1);
    let mut seen = Vec::new();
    server.for_each_client(|client, name, frames| {
        seen.push((client, String::from(name), frames));
    });
    assert_eq!(seen, vec![(2, String::from("gb"), 3)]);
    // Destroying the surface drops the counter.
    assert!(server.destroy(&mut de, 2001));
    assert_eq!(server.frames_for(2), 0);
}

#[test]
fn front_titlebar_clicks_do_not_fall_through_to_a_rear_surface() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.create(&mut de, 2, 200, 120));
    let rear_window = server.window_for(1).unwrap();
    let front_window = server.window_for(2).unwrap();
    let rear = de.window(rear_window).unwrap().rect;
    // The front window's title bar/upper border overlaps the rear window's
    // client area.
    de.set_window_rect(
        front_window,
        Rect::new(rear.x + 60, rear.y + 40, 200, 120),
    );
    de.focus(front_window);
    server.take_events();

    let title = de.window(front_window).unwrap().titlebar_rect();
    let (title_x, title_y) = (title.x + title.w / 2, title.y + title.h / 2);
    let rear_client = de.window(rear_window).unwrap().client_rect();
    assert!(
        rear_client.contains(title_x, title_y),
        "test setup: title bar must overlap the rear client area"
    );

    // Hover on the front title bar: no surface (the DE owns the chrome) and
    // the rear surface must not receive a MOVE/BUTTON.
    assert_eq!(server.pointer_move(&de, title_x, title_y), None);
    assert!(server.pointer_move(&de, title_x, title_y).is_none());
    assert!(server.pointer_button(&mut de, title_x, title_y, 0, true).is_none());
    let events = server.take_events();
    assert!(
        events.is_empty() || events.iter().all(|(id, _)| *id != 1),
        "rear surface must not receive events through the title bar: {events:?}"
    );

    // The front client area still belongs to the front surface …
    let front_client = de.window(front_window).unwrap().client_rect();
    let delivery = server
        .pointer_move(&de, front_client.x + 10, front_client.y + 10)
        .expect("front client");
    assert_eq!(delivery.0, 2);
    // … and an uncovered rear client area still reaches the rear surface.
    let delivery = server
        .pointer_move(&de, rear_client.x + 5, rear_client.y + 5)
        .expect("rear client");
    assert_eq!(delivery.0, 1);
}

#[test]
fn hover_follows_the_topmost_window_and_leaves_on_its_titlebar() {
    let (mut de, mut server) = setup();
    assert!(server.create(&mut de, 1, 200, 120));
    assert!(server.create(&mut de, 2, 200, 120));
    let rear_window = server.window_for(1).unwrap();
    let front_window = server.window_for(2).unwrap();
    let rear = de.window(rear_window).unwrap().rect;
    de.set_window_rect(
        front_window,
        Rect::new(rear.x + 60, rear.y + 40, 200, 120),
    );
    de.focus(front_window);
    let rear_client = de.window(rear_window).unwrap().client_rect();
    let front_client = de.window(front_window).unwrap().client_rect();
    let title = de.window(front_window).unwrap().titlebar_rect();

    server.take_events();
    server.pointer_move(&de, rear_client.x + 5, rear_client.y + 5);
    let events = server.take_events();
    assert!(events.iter().any(|(id, event)| *id == 1
        && matches!(event, Event::Pointer { kind: 1, .. })));

    // Moving onto the front title bar must send LEAVE for the rear surface.
    assert_eq!(
        server.pointer_move(&de, title.x + title.w / 2, title.y + title.h / 2),
        None
    );
    let events = server.take_events();
    assert!(events.iter().any(|(id, event)| *id == 1
        && matches!(event, Event::Pointer { kind: 2, .. })),
        "LEAVE on title bar: {events:?}");

    // Moving into the front client area enters the front surface.
    server.pointer_move(&de, front_client.x + 10, front_client.y + 10);
    let events = server.take_events();
    assert!(events.iter().any(|(id, event)| *id == 2
        && matches!(event, Event::Pointer { kind: 1, .. })));
}
