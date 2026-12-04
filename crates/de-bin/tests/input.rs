//! rkos HID wire decoding (`/dev/input0`, 8-byte records).

use rkos_de_bin::input::{InputDecoder, RawEvent};
use rkos_de_bin::InputEvent;
use rkos_terminal::Key;

fn decoder() -> InputDecoder {
    InputDecoder::new((1024, 768))
}

fn event(bytes: [u8; 8]) -> RawEvent {
    RawEvent::from_bytes(&bytes)
}

#[test]
fn decodes_the_documented_examples() {
    let mut decoder = decoder();
    // A press, USB-HID.
    assert_eq!(
        decoder.feed(event([0x01, 0x21, 0x00, 0x00, 0x41, 0x00, 0x00, 0x00])),
        Some(InputEvent::Key(Key::Char('A')))
    );
    // Move auf (1023, 767).
    assert_eq!(
        decoder.feed(event([0x02, 0x11, 0x00, 0x00, 0xFF, 0x03, 0xFF, 0x02])),
        Some(InputEvent::PointerMove { x: 1023, y: 767 })
    );
    // Linksklick press.
    assert_eq!(
        decoder.feed(event([0x03, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])),
        Some(InputEvent::PointerButton {
            button: 0,
            pressed: true
        })
    );
    // Wheel carries the delta as a sign-extended i8.
    assert_eq!(
        decoder.feed(event([0x04, 0x10, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF])),
        Some(InputEvent::PointerWheel { delta: -1 })
    );
}

#[test]
fn key_codes_map_to_the_desktop_keys() {
    let mut decoder = decoder();
    for (code, key) in [
        (0x0002u16, Key::Enter),
        (0x0005, Key::Escape),
        (0x0006, Key::Up),
        (0x000E, Key::Delete),
        (0x000F, Key::Interrupt),
        (0x0011, Key::CtrlD),
        (0x0012, Key::F(1)),
        (0x001D, Key::F(12)),
    ] {
        let bytes = [0x01, 0x01, code as u8, (code >> 8) as u8, 0, 0, 0, 0];
        assert_eq!(
            decoder.feed(event(bytes)),
            Some(InputEvent::Key(key)),
            "{code:#x}"
        );
    }
}

#[test]
fn release_bad_records_and_unknown_buttons_are_ignored() {
    let mut decoder = decoder();
    // A release (bit0 clear) reaches the focused app for held keys.
    assert_eq!(
        decoder.feed(event([0x01, 0x20, 0x00, 0x00, 0x41, 0, 0, 0])),
        Some(InputEvent::KeyRelease(Key::Char('A')))
    );
    // Unknown kind, invalid unicode, unknown button id.
    assert_eq!(decoder.feed(event([0x09, 0x01, 0, 0, 0, 0, 0, 0])), None);
    assert_eq!(
        decoder.feed(event([0x01, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF])),
        None
    );
    assert_eq!(
        decoder.feed(event([0x03, 0x01, 0x03, 0x00, 0, 0, 0, 0])),
        None
    );
}

#[test]
fn relative_moves_accumulate_and_clamp() {
    let mut decoder = decoder();
    // flags bit0 = 0 -> relative; value = dx | dy<<16 (i16).
    let bytes = [0x02, 0x00, 0, 0, 0x0A, 0x00, 0x14, 0x00];
    assert_eq!(
        decoder.feed(event(bytes)),
        Some(InputEvent::PointerMove { x: 10, y: 20 })
    );
    let bytes = [0x02, 0x00, 0, 0, 0xF6, 0xFF, 0x00, 0x00];
    assert_eq!(
        decoder.feed(event(bytes)),
        Some(InputEvent::PointerMove { x: 0, y: 20 })
    );
}

#[test]
fn absolute_moves_are_exact_pixels() {
    let mut decoder = decoder();
    for (x, y) in [(100u32, 100u32), (500, 500), (1000, 700)] {
        let value = x | (y << 16);
        let bytes = [
            0x02,
            0x01,
            0,
            0,
            value as u8,
            (value >> 8) as u8,
            (value >> 16) as u8,
            (value >> 24) as u8,
        ];
        let event = decoder.feed(event(bytes)).expect("move");
        assert!(
            matches!(event, InputEvent::PointerMove { x: ex, y: ey } if ex == x as i32 && ey == y as i32),
            "expected ({x},{y}), got {event:?}"
        );
        assert_eq!(decoder.pointer(), (x as i32, y as i32));
    }
}

#[test]
fn right_and_middle_buttons_decode_with_press_and_release() {
    let mut decoder = decoder();
    for button in [1u8, 2u8] {
        let press = [0x03, 0x01, button, 0x00, 0, 0, 0, 0];
        assert_eq!(
            decoder.feed(event(press)),
            Some(InputEvent::PointerButton {
                button,
                pressed: true
            }),
            "button {button} press"
        );
        let release = [0x03, 0x00, button, 0x00, 0, 0, 0, 0];
        assert_eq!(
            decoder.feed(event(release)),
            Some(InputEvent::PointerButton {
                button,
                pressed: false
            }),
            "button {button} release"
        );
    }
}
