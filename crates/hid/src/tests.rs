//! Host tests: no QEMU, no hardware. `cargo test` in `crates/hid`.

use rkos_terminal::Key;

use crate::keymap::usage_to_key;
use crate::*;

fn kb_report(modifiers: u8, keys: &[u8]) -> [u8; 8] {
    let mut report = [0u8; 8];
    report[0] = modifiers;
    for (index, &usage) in keys.iter().take(6).enumerate() {
        report[2 + index] = usage;
    }
    report
}

fn feed_keyboard(keyboard: &mut HidBootKeyboard, report: &[u8]) -> Events {
    let mut events = Events::new();
    keyboard.feed(report, &mut events);
    events
}

fn feed_tablet(tablet: &mut HidTablet, report: &[u8]) -> Events {
    let mut events = Events::new();
    tablet.feed(report, &mut events);
    events
}

fn feed_mouse(mouse: &mut HidMouse, report: &[u8]) -> Events {
    let mut events = Events::new();
    mouse.feed(report, &mut events);
    events
}

fn tablet_report(buttons: u8, x: u16, y: u16, wheel: Option<i8>) -> [u8; 6] {
    let mut report = [0u8; 6];
    report[0] = buttons;
    report[1..3].copy_from_slice(&x.to_le_bytes());
    report[3..5].copy_from_slice(&y.to_le_bytes());
    if let Some(delta) = wheel {
        report[5] = delta as u8;
    }
    report
}

// --- keyboard ---------------------------------------------------------------

#[test]
fn press_a_emits_char_a() {
    let mut keyboard = HidBootKeyboard::new();
    let events = feed_keyboard(&mut keyboard, &kb_report(0, &[0x04]));
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0],
        Event::Key(KeyEvent {
            key: Key::Char('a'),
            pressed: true
        })
    );
    assert_eq!(keyboard.pressed_count(), 1);
}

#[test]
fn shift_a_emits_uppercase_and_release_keeps_shifted_key() {
    let mut keyboard = HidBootKeyboard::new();
    let events = feed_keyboard(&mut keyboard, &kb_report(0x02, &[0x04]));
    assert_eq!(events[0].key().unwrap().key, Key::Char('A'));

    // Shift is released before the key itself: the release must still be 'A'.
    let events = feed_keyboard(&mut keyboard, &kb_report(0, &[]));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].key().unwrap().key, Key::Char('A'));
    assert!(!events[0].key().unwrap().pressed);
}

#[test]
fn ctrl_c_d_l_match_virtio_convention() {
    for (usage, expected) in [
        (0x06, Key::Interrupt),
        (0x07, Key::CtrlD),
        (0x0F, Key::CtrlL),
        (0x04, Key::Unknown), // Ctrl+A has no special Key in rkos
    ] {
        let mut keyboard = HidBootKeyboard::new();
        let events = feed_keyboard(&mut keyboard, &kb_report(0x01, &[usage]));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].key().unwrap().key, expected);
        assert!(events[0].key().unwrap().pressed);
    }
}

#[test]
fn held_key_does_not_repeat() {
    let mut keyboard = HidBootKeyboard::new();
    let report = kb_report(0, &[0x04]);
    assert_eq!(feed_keyboard(&mut keyboard, &report).len(), 1);
    assert!(feed_keyboard(&mut keyboard, &report).is_empty());
}

#[test]
fn release_emits_release_transition() {
    let mut keyboard = HidBootKeyboard::new();
    feed_keyboard(&mut keyboard, &kb_report(0, &[0x04]));
    let events = feed_keyboard(&mut keyboard, &kb_report(0, &[]));
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0],
        Event::Key(KeyEvent {
            key: Key::Char('a'),
            pressed: false
        })
    );
}

#[test]
fn rollover_releases_tracked_keys_without_pressing_0x01() {
    let mut keyboard = HidBootKeyboard::new();
    feed_keyboard(&mut keyboard, &kb_report(0, &[0x04, 0x05]));
    assert_eq!(keyboard.pressed_count(), 2);

    let events = feed_keyboard(&mut keyboard, &kb_report(0, &[0x01]));
    assert!(keyboard.rollover());
    assert_eq!(events.len(), 2);
    for event in events.iter() {
        let key = event.key().expect("key release");
        assert!(!key.pressed);
        assert!(matches!(key.key, Key::Char('a') | Key::Char('b')));
    }
    assert_eq!(keyboard.pressed_count(), 0);
}

#[test]
fn rollover_when_idle_emits_nothing() {
    let mut keyboard = HidBootKeyboard::new();
    let events = feed_keyboard(&mut keyboard, &kb_report(0, &[0x01, 0x01]));
    assert!(events.is_empty());
    assert!(keyboard.rollover());
}

#[test]
fn duplicate_usage_in_one_report_presses_once() {
    let mut keyboard = HidBootKeyboard::new();
    let events = feed_keyboard(&mut keyboard, &kb_report(0, &[0x04, 0x04, 0x05]));
    assert_eq!(events.len(), 2);
    assert_eq!(keyboard.pressed_count(), 2);
}

#[test]
fn all_function_keys_map() {
    for number in 1..=12u8 {
        let usage = 0x39 + number;
        let mut keyboard = HidBootKeyboard::new();
        let events = feed_keyboard(&mut keyboard, &kb_report(0, &[usage]));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].key().unwrap().key, Key::F(number));
        assert!(events[0].key().unwrap().pressed);
    }
}

#[test]
fn navigation_keys_map() {
    let cases = [
        (0x4A, Key::Home),
        (0x4B, Key::PageUp),
        (0x4C, Key::Delete),
        (0x4D, Key::End),
        (0x4E, Key::PageDown),
        (0x4F, Key::Right),
        (0x50, Key::Left),
        (0x51, Key::Down),
        (0x52, Key::Up),
        (0x28, Key::Enter),
        (0x29, Key::Escape),
        (0x2A, Key::Backspace),
        (0x2B, Key::Tab),
    ];
    for (usage, expected) in cases {
        let mut keyboard = HidBootKeyboard::new();
        let events = feed_keyboard(&mut keyboard, &kb_report(0, &[usage]));
        assert_eq!(events[0].key().unwrap().key, expected, "usage {usage:#04x}");
    }
    assert_eq!(
        usage_to_key(0x2C, false, false),
        Some(Key::Char(' '))
    );
}

#[test]
fn shifted_symbols_map() {
    let cases = [
        (0x1E, '1', '!'),
        (0x1F, '2', '@'),
        (0x2D, '-', '_'),
        (0x2E, '=', '+'),
        (0x33, ';', ':'),
        (0x34, '\'', '"'),
        (0x38, '/', '?'),
    ];
    for (usage, normal, upper) in cases {
        assert_eq!(usage_to_key(usage, false, false), Some(Key::Char(normal)));
        assert_eq!(usage_to_key(usage, true, false), Some(Key::Char(upper)));
    }
}

#[test]
fn umlauts_and_unknown_usages_are_ignored() {
    let mut keyboard = HidBootKeyboard::new();
    // 0x64.. are non-US/international usages, 0x39 Caps Lock, 0xE8 reserved.
    let events = feed_keyboard(&mut keyboard, &kb_report(0, &[0x64, 0x65, 0x39, 0xE8]));
    assert!(events.is_empty());
    assert!(usage_to_key(0x64, false, false).is_none());
    assert!(usage_to_key(0x39, false, false).is_none());
}

#[test]
fn short_reports_never_panic() {
    let mut keyboard = HidBootKeyboard::new();
    for len in 0..8 {
        let report = [0u8; 7];
        let mut events = Events::new();
        keyboard.feed(&report[..len], &mut events);
        assert!(events.is_empty());
    }
    assert_eq!(keyboard.reports(), 0);
}

#[test]
fn modifier_accessors_cover_both_sides() {
    let left = Modifiers::from_bits(0x0F); // LCtrl, LShift, LAlt, LGui
    assert!(left.shift() && left.ctrl() && left.alt() && left.gui());
    let right = Modifiers::from_bits(0xF0);
    assert!(right.shift() && right.ctrl() && right.alt() && right.gui());
    let none = Modifiers::default();
    assert!(!none.shift() && !none.ctrl() && !none.alt() && !none.gui());
}

// --- tablet ----------------------------------------------------------------

#[test]
fn tablet_maps_absolute_to_screen_and_clamps() {
    let mut tablet = HidTablet::new(1024, 768);
    let events = feed_tablet(&mut tablet, &tablet_report(0, 0, 0, None));
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 0, y: 0 })
    );
    let events = feed_tablet(&mut tablet, &tablet_report(0, 32767, 32767, None));
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 1023, y: 767 })
    );
    // Out-of-range raw values clamp to the last pixel (fresh tablet, so the
    // clamped position is a real move).
    let mut clamped = HidTablet::new(1024, 768);
    let events = feed_tablet(&mut clamped, &tablet_report(0, 0xFFFF, 0xFFFF, None));
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 1023, y: 767 })
    );
}

#[test]
fn tablet_center_maps_to_half_screen() {
    let mut tablet = HidTablet::new(1024, 768);
    let events = feed_tablet(&mut tablet, &tablet_report(0, 16383, 16383, None));
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 511, y: 383 })
    );
    assert_eq!(tablet.position(), (511, 383));
}

#[test]
fn tablet_buttons_and_wheel() {
    let mut tablet = HidTablet::new(800, 600);
    let events = feed_tablet(&mut tablet, &tablet_report(0x01, 100, 100, Some(1)));
    assert_eq!(events.len(), 3); // move, press, wheel
    assert!(matches!(
        events[1],
        Event::Pointer(PointerEvent::Button {
            left: true,
            pressed: true
        })
    ));
    assert_eq!(events[2], Event::Pointer(PointerEvent::Wheel { delta: 1 }));
    assert_eq!(tablet.buttons(), (true, false, false));

    let events = feed_tablet(&mut tablet, &tablet_report(0x03, 100, 100, Some(-1)));
    assert_eq!(tablet.buttons(), (true, true, false));
    assert_eq!(events.len(), 1); // only the wheel; left/right state unchanged
    assert_eq!(events[0], Event::Pointer(PointerEvent::Wheel { delta: -1 }));

    let events = feed_tablet(&mut tablet, &tablet_report(0, 100, 100, None));
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        Event::Pointer(PointerEvent::Button {
            left: true,
            pressed: false
        })
    ));
}

#[test]
fn tablet_short_report_is_ignored() {
    let mut tablet = HidTablet::new(1024, 768);
    let mut events = Events::new();
    tablet.feed(&[0, 1, 2], &mut events);
    assert!(events.is_empty());
    assert_eq!(tablet.reports(), 0);
}

#[test]
fn tablet_set_screen_size_rescales_last_position() {
    let mut tablet = HidTablet::new(1024, 768);
    feed_tablet(&mut tablet, &tablet_report(0, 32767, 32767, None));
    tablet.set_screen_size(800, 600);
    assert_eq!(tablet.position(), (799, 599));
}

// --- mouse -----------------------------------------------------------------

#[test]
fn mouse_relative_movement_and_buttons() {
    let mut mouse = HidMouse::new(1024, 768);
    assert_eq!(mouse.position(), (512, 384));
    let events = feed_mouse(&mut mouse, &[0x00, 10, 20, 0]);
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 522, y: 404 })
    );

    let events = feed_mouse(&mut mouse, &[0x01, 0, 0, 0]);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        Event::Pointer(PointerEvent::Button {
            left: true,
            pressed: true
        })
    ));

    // Keep the left button held so the wheel report only emits the wheel.
    let events = feed_mouse(&mut mouse, &[0x01, 0, 0, 1]);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0], Event::Pointer(PointerEvent::Wheel { delta: 1 }));
}

#[test]
fn mouse_clamps_at_screen_edges_and_ignores_short_reports() {
    let mut mouse = HidMouse::new(100, 100);
    let events = feed_mouse(&mut mouse, &[0, 127, 127, 0]);
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 99, y: 99 })
    );
    let events = feed_mouse(&mut mouse, &[0, 0x81, 0x81, 0]);
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 0, y: 0 })
    );
    let mut events_out = Events::new();
    mouse.feed(&[0, 1], &mut events_out);
    assert!(events_out.is_empty());
}

#[test]
fn mouse_zero_delta_is_not_a_move() {
    let mut mouse = HidMouse::new(1024, 768);
    let events = feed_mouse(&mut mouse, &[0, 0, 0, 0]);
    assert!(events.is_empty());
}

// --- InputSource / callback -------------------------------------------------

#[test]
fn input_source_dispatches_and_callback_receives_events() {
    let mut source = InputSource::Keyboard(HidBootKeyboard::new());
    let events = source.feed_report(&kb_report(0, &[0x04]));
    assert_eq!(events.len(), 1);

    let mut seen = Vec::new();
    source.feed_report_with(&kb_report(0, &[]), |event| seen.push(event));
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0],
        Event::Key(KeyEvent {
            key: Key::Char('a'),
            pressed: false
        })
    );
}

#[test]
fn input_source_tablet_and_mouse() {
    let mut tablet = InputSource::Tablet(HidTablet::new(1024, 768));
    let events = tablet.feed_report(&tablet_report(0, 32767, 32767, None));
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 1023, y: 767 })
    );

    let mut mouse = InputSource::Mouse(HidMouse::new(1024, 768));
    let events = mouse.feed_report(&[0, 5, 5, 0]);
    assert_eq!(
        events[0],
        Event::Pointer(PointerEvent::Move { x: 517, y: 389 })
    );
}

#[test]
fn events_list_is_bounded() {
    let mut events = Events::new();
    for _ in 0..MAX_EVENTS {
        assert!(events.push(Event::Key(KeyEvent {
            key: Key::Unknown,
            pressed: true
        })));
    }
    assert!(!events.push(Event::Key(KeyEvent {
        key: Key::Unknown,
        pressed: true
    })));
    assert_eq!(events.len(), MAX_EVENTS);
}

// --- wire format (/dev/input0) ---------------------------------------------

#[test]
fn wire_key_layout_is_documented_byte_order() {
    let bytes = wire::encode(
        Event::Key(KeyEvent {
            key: Key::Char('A'),
            pressed: true,
        }),
        wire::Source::UsbHid,
    );
    assert_eq!(bytes, [0x01, 0x21, 0x00, 0x00, 0x41, 0x00, 0x00, 0x00]);
    let decoded = wire::decode(&bytes).unwrap();
    assert_eq!(decoded.source, wire::Source::UsbHid);
    assert_eq!(
        decoded.event,
        Event::Key(KeyEvent {
            key: Key::Char('A'),
            pressed: true
        })
    );
}

#[test]
fn wire_round_trips_all_event_shapes() {
    let cases = [
        Event::Key(KeyEvent {
            key: Key::Char('ä'),
            pressed: true,
        }),
        Event::Key(KeyEvent {
            key: Key::F(1),
            pressed: true,
        }),
        Event::Key(KeyEvent {
            key: Key::F(12),
            pressed: false,
        }),
        Event::Key(KeyEvent {
            key: Key::PageDown,
            pressed: true,
        }),
        Event::Key(KeyEvent {
            key: Key::Unknown,
            pressed: false,
        }),
        Event::Pointer(PointerEvent::Move { x: 1023, y: 767 }),
        Event::Pointer(PointerEvent::Move { x: 65535, y: 0 }),
        Event::Pointer(PointerEvent::Button {
            left: true,
            pressed: true,
        }),
        Event::Pointer(PointerEvent::Button {
            left: true,
            pressed: false,
        }),
        Event::Pointer(PointerEvent::Wheel { delta: -1 }),
        Event::Pointer(PointerEvent::Wheel { delta: 127 }),
    ];
    for event in cases {
        let bytes = wire::encode(event, wire::Source::VirtioInput);
        let decoded = wire::decode(&bytes).unwrap();
        assert_eq!(decoded.source, wire::Source::VirtioInput);
        assert_eq!(decoded.event, event);
    }
}

#[test]
fn wire_move_packs_xy_little_endian() {
    let bytes = wire::encode(
        Event::Pointer(PointerEvent::Move { x: 1023, y: 767 }),
        wire::Source::Unknown,
    );
    assert_eq!(bytes[0], wire::KIND_MOVE);
    assert_eq!(bytes[1], 0x01); // absolute
    let value = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    assert_eq!(value, 1023 | (767 << 16));
    assert_eq!(
        wire::decode(&bytes).unwrap().event,
        Event::Pointer(PointerEvent::Move { x: 1023, y: 767 })
    );
}

#[test]
fn wire_wheel_is_sign_extended_byte() {
    let bytes = wire::encode(
        Event::Pointer(PointerEvent::Wheel { delta: -1 }),
        wire::Source::Unknown,
    );
    assert_eq!(bytes[0], wire::KIND_WHEEL);
    assert_eq!([bytes[4], bytes[5], bytes[6], bytes[7]], [0xFF; 4]);
    assert_eq!(
        wire::decode(&bytes).unwrap().event,
        Event::Pointer(PointerEvent::Wheel { delta: -1 })
    );
}

#[test]
fn wire_rejects_invalid_records_without_panicking() {
    assert!(wire::decode(&[]).is_none());
    assert!(wire::decode(&[0u8; 7]).is_none());

    let mut unknown_kind = [0u8; 8];
    unknown_kind[0] = 0x7F;
    assert!(wire::decode(&unknown_kind).is_none());

    let mut bad_scalar = [0u8; 8];
    bad_scalar[0] = wire::KIND_KEY;
    bad_scalar[1] = 0x01;
    bad_scalar[4..8].copy_from_slice(&0xD800u32.to_le_bytes()); // surrogate
    assert!(wire::decode(&bad_scalar).is_none());

    let mut unknown_key = [0u8; 8];
    unknown_key[0] = wire::KIND_KEY;
    unknown_key[2..4].copy_from_slice(&0x00FFu16.to_le_bytes());
    assert!(wire::decode(&unknown_key).is_none());

    // Right/middle button records are reserved in stage 1.
    let mut right_button = [0u8; 8];
    right_button[0] = wire::KIND_BUTTON;
    right_button[1] = 0x01;
    right_button[2..4].copy_from_slice(&wire::BUTTON_RIGHT.to_le_bytes());
    assert!(wire::decode(&right_button).is_none());
}

#[test]
fn wire_source_bits_survive_reserved_flag_bits() {
    for source in [
        wire::Source::Unknown,
        wire::Source::VirtioInput,
        wire::Source::UsbHid,
        wire::Source::Reserved,
    ] {
        let mut bytes = wire::encode(
            Event::Key(KeyEvent {
                key: Key::Enter,
                pressed: true,
            }),
            source,
        );
        bytes[1] |= 0x0E; // reserved bits 1-3 must be ignored on read
        assert_eq!(wire::decode(&bytes).unwrap().source, source);
    }
}
