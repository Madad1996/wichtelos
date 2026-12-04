//! Binary wire format for `/dev/input0`.
//!
//! The kernel does not interpret input events: it forwards the records of every
//! input source (virtio-input, xHCI/HID, ...) as a byte stream. The desktop
//! process reads that stream and applies its own policy ("last source wins" is
//! a DE decision, not a kernel one).
//!
//! # Framing
//!
//! The stream is a sequence of **fixed 8-byte little-endian records**, with no
//! header and no record alignment beyond that. A reader must buffer partial
//! reads and must never assume that one `read()` returns a whole number of
//! records.
//!
//! | offset | size | field | meaning |
//! |---|---|---|---|
//! | 0 | 1 | `kind` | [`KIND_KEY`], [`KIND_MOVE`], [`KIND_BUTTON`], [`KIND_WHEEL`] |
//! | 1 | 1 | `flags` | bit0 pressed/absolute, bits4-5 source, rest reserved 0 |
//! | 2 | 2 | `code` | key code / button id, little endian |
//! | 4 | 4 | `value` | payload, little endian |
//!
//! # Kinds
//!
//! * `KIND_KEY`: `flags.bit0` = pressed; `code` = key code below; `value` =
//!   Unicode scalar for [`KEY_CHAR`], otherwise 0.
//! * `KIND_MOVE`: `flags.bit0` = 1 (absolute); `value` = `x | (y << 16)` with
//!   screen pixels in `0..=65535`.
//! * `KIND_BUTTON`: `flags.bit0` = pressed; `code` = 0 left, 1 right,
//!   2 middle (right/middle are reserved for later; the stage-1 decoder only
//!   accepts left).
//! * `KIND_WHEEL`: `value` = wheel delta as sign-extended `i8`.
//!
//! # Sources
//!
//! `flags` bits 4-5 carry the source id ([`Source`]). The kernel tags records
//! on the way out; it never merges or arbitrates between sources.
//!
//! Records this module cannot decode (unknown kind/code, invalid scalar,
//! reserved button) are rejected with `None`; callers skip them and continue
//! with the next 8-byte record.
use crate::{Event, KeyEvent, PointerEvent};
use rkos_terminal::Key;

/// Size of one record in bytes.
pub const EVENT_SIZE: usize = 8;

/// Key record.
pub const KIND_KEY: u8 = 0x01;
/// Absolute pointer move record.
pub const KIND_MOVE: u8 = 0x02;
/// Pointer button record.
pub const KIND_BUTTON: u8 = 0x03;
/// Wheel record.
pub const KIND_WHEEL: u8 = 0x04;

// Key codes (stable, little endian `u16`).
/// `Key::Char`: `value` carries the Unicode scalar.
pub const KEY_CHAR: u16 = 0x0000;
/// `Key::Unknown`.
pub const KEY_UNKNOWN: u16 = 0x0001;
/// `Key::Enter`.
pub const KEY_ENTER: u16 = 0x0002;
/// `Key::Backspace`.
pub const KEY_BACKSPACE: u16 = 0x0003;
/// `Key::Tab`.
pub const KEY_TAB: u16 = 0x0004;
/// `Key::Escape`.
pub const KEY_ESCAPE: u16 = 0x0005;
/// `Key::Up`.
pub const KEY_UP: u16 = 0x0006;
/// `Key::Down`.
pub const KEY_DOWN: u16 = 0x0007;
/// `Key::Left`.
pub const KEY_LEFT: u16 = 0x0008;
/// `Key::Right`.
pub const KEY_RIGHT: u16 = 0x0009;
/// `Key::Home`.
pub const KEY_HOME: u16 = 0x000A;
/// `Key::End`.
pub const KEY_END: u16 = 0x000B;
/// `Key::PageUp`.
pub const KEY_PAGE_UP: u16 = 0x000C;
/// `Key::PageDown`.
pub const KEY_PAGE_DOWN: u16 = 0x000D;
/// `Key::Delete`.
pub const KEY_DELETE: u16 = 0x000E;
/// `Key::Interrupt` (Ctrl+C).
pub const KEY_INTERRUPT: u16 = 0x000F;
/// `Key::CtrlL`.
pub const KEY_CTRL_L: u16 = 0x0010;
/// `Key::CtrlD`.
pub const KEY_CTRL_D: u16 = 0x0011;

/// Ctrl+R (DE shortcut, see `rkos_terminal::Key::CtrlR`).
/// F1..F12 use `0x0012..=0x001D`, so the reserved range ends at `0x001E`.
pub const KEY_CTRL_R: u16 = 0x001E;
/// `Key::F(1)`; F1..F12 are `0x0012..=0x001D`.
pub const KEY_F1: u16 = 0x0012;

// Pointer button ids.
/// Left mouse button.
pub const BUTTON_LEFT: u16 = 0;
/// Right mouse button (reserved for later; stage-1 decoder rejects it).
pub const BUTTON_RIGHT: u16 = 1;
/// Middle mouse button (reserved for later; stage-1 decoder rejects it).
pub const BUTTON_MIDDLE: u16 = 2;

/// Record source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Source {
    /// No source information.
    Unknown = 0,
    /// virtio-input (keyboard/tablet).
    VirtioInput = 1,
    /// USB HID via xHCI.
    UsbHid = 2,
    /// Reserved.
    Reserved = 3,
}

impl Source {
    /// Decode the two source bits.
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Source::VirtioInput,
            2 => Source::UsbHid,
            3 => Source::Reserved,
            _ => Source::Unknown,
        }
    }
}

/// One decoded record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireEvent {
    /// Decoded input event.
    pub event: Event,
    /// Source that produced it.
    pub source: Source,
}

/// Encode one event plus its source into an 8-byte record.
pub fn encode(event: Event, source: Source) -> [u8; EVENT_SIZE] {
    let source_bits = (source as u8 & 0x03) << 4;
    let (kind, flags, code, value) = match event {
        Event::Key(KeyEvent { key, pressed }) => {
            let (code, value) = encode_key(key);
            let flags = source_bits | if pressed { 1 } else { 0 };
            (KIND_KEY, flags, code, value)
        }
        Event::Pointer(PointerEvent::Move { x, y }) => {
            let x = x.clamp(0, u16::MAX as i32) as u32;
            let y = y.clamp(0, u16::MAX as i32) as u32;
            // bit0 = absolute (currently the only mode).
            (KIND_MOVE, source_bits | 1, 0, x | (y << 16))
        }
        Event::Pointer(PointerEvent::Button { left: _, pressed }) => {
            // `PointerEvent::Button` has no button identity beyond "left";
            // right/middle use `BUTTON_RIGHT`/`BUTTON_MIDDLE` once the event
            // type grows that field.
            let flags = source_bits | if pressed { 1 } else { 0 };
            (KIND_BUTTON, flags, BUTTON_LEFT, 0)
        }
        Event::Pointer(PointerEvent::Wheel { delta }) => {
            (KIND_WHEEL, source_bits, 0, delta as i32 as u32)
        }
    };

    let mut bytes = [0u8; EVENT_SIZE];
    bytes[0] = kind;
    bytes[1] = flags;
    bytes[2..4].copy_from_slice(&code.to_le_bytes());
    bytes[4..8].copy_from_slice(&value.to_le_bytes());
    bytes
}

/// Decode one 8-byte record. Returns `None` for short, unknown or invalid
/// records; callers skip 8 bytes and continue.
pub fn decode(bytes: &[u8]) -> Option<WireEvent> {
    if bytes.len() < EVENT_SIZE {
        return None;
    }
    let kind = bytes[0];
    let flags = bytes[1];
    let code = u16::from_le_bytes([bytes[2], bytes[3]]);
    let value = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let source = Source::from_bits((flags >> 4) & 0x03);

    let event = match kind {
        KIND_KEY => {
            let key = decode_key(code, value)?;
            Event::Key(KeyEvent {
                key,
                pressed: flags & 0x01 != 0,
            })
        }
        KIND_MOVE => {
            let x = (value & 0xFFFF) as i32;
            let y = (value >> 16) as i32;
            Event::Pointer(PointerEvent::Move { x, y })
        }
        KIND_BUTTON => {
            if code != BUTTON_LEFT {
                // Right/middle are reserved for later revisions.
                return None;
            }
            Event::Pointer(PointerEvent::Button {
                left: true,
                pressed: flags & 0x01 != 0,
            })
        }
        KIND_WHEEL => Event::Pointer(PointerEvent::Wheel {
            delta: value as i8,
        }),
        _ => return None,
    };
    Some(WireEvent { event, source })
}

fn encode_key(key: Key) -> (u16, u32) {
    let (code, value) = match key {
        Key::Char(ch) => (KEY_CHAR, ch as u32),
        Key::Unknown => (KEY_UNKNOWN, 0),
        Key::Enter => (KEY_ENTER, 0),
        Key::Backspace => (KEY_BACKSPACE, 0),
        Key::Tab => (KEY_TAB, 0),
        Key::Escape => (KEY_ESCAPE, 0),
        Key::Up => (KEY_UP, 0),
        Key::Down => (KEY_DOWN, 0),
        Key::Left => (KEY_LEFT, 0),
        Key::Right => (KEY_RIGHT, 0),
        Key::Home => (KEY_HOME, 0),
        Key::End => (KEY_END, 0),
        Key::PageUp => (KEY_PAGE_UP, 0),
        Key::PageDown => (KEY_PAGE_DOWN, 0),
        Key::Delete => (KEY_DELETE, 0),
        Key::Interrupt => (KEY_INTERRUPT, 0),
        Key::CtrlL => (KEY_CTRL_L, 0),
        Key::CtrlD => (KEY_CTRL_D, 0),
        Key::CtrlR => (KEY_CTRL_R, 0),
        Key::F(number) if (1..=12).contains(&number) => (KEY_F1 + (number as u16 - 1), 0),
        Key::F(_) => (KEY_UNKNOWN, 0),
    };
    (code, value)
}

fn decode_key(code: u16, value: u32) -> Option<Key> {
    let key = match code {
        KEY_CHAR => Key::Char(char::from_u32(value)?),
        KEY_UNKNOWN => Key::Unknown,
        KEY_ENTER => Key::Enter,
        KEY_BACKSPACE => Key::Backspace,
        KEY_TAB => Key::Tab,
        KEY_ESCAPE => Key::Escape,
        KEY_UP => Key::Up,
        KEY_DOWN => Key::Down,
        KEY_LEFT => Key::Left,
        KEY_RIGHT => Key::Right,
        KEY_HOME => Key::Home,
        KEY_END => Key::End,
        KEY_PAGE_UP => Key::PageUp,
        KEY_PAGE_DOWN => Key::PageDown,
        KEY_DELETE => Key::Delete,
        KEY_INTERRUPT => Key::Interrupt,
        KEY_CTRL_L => Key::CtrlL,
        KEY_CTRL_D => Key::CtrlD,
        KEY_CTRL_R => Key::CtrlR,
        code if (KEY_F1..KEY_F1 + 12).contains(&code) => Key::F((code - KEY_F1 + 1) as u8),
        _ => return None,
    };
    Some(key)
}
