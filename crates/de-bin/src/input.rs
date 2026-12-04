//! `/dev/input0` decoding: rkos HID wire records -> desktop events.
//!
//! Fixed 8-byte records (LE), see `docs/INTERFACES.md` 4b:
//! `kind u8 | flags u8 | code u16 | value u32`. Kind 1=Key, 2=Move (absolute
//! when flags.bit0), 3=Button, 4=Wheel. Bad records are ignored; the reader
//! buffers partial reads.

use rkos_terminal::Key;

use crate::process::InputEvent;

pub const KIND_KEY: u8 = 0x01;
pub const KIND_MOVE: u8 = 0x02;
pub const KIND_BUTTON: u8 = 0x03;
pub const KIND_WHEEL: u8 = 0x04;

pub const KEY_CHAR: u16 = 0x0000;
pub const KEY_UNKNOWN: u16 = 0x0001;
pub const KEY_ENTER: u16 = 0x0002;
pub const KEY_BACKSPACE: u16 = 0x0003;
pub const KEY_TAB: u16 = 0x0004;
pub const KEY_ESCAPE: u16 = 0x0005;
pub const KEY_UP: u16 = 0x0006;
pub const KEY_DOWN: u16 = 0x0007;
pub const KEY_LEFT: u16 = 0x0008;
pub const KEY_RIGHT: u16 = 0x0009;
pub const KEY_HOME: u16 = 0x000A;
pub const KEY_END: u16 = 0x000B;
pub const KEY_PAGEUP: u16 = 0x000C;
pub const KEY_PAGEDOWN: u16 = 0x000D;
pub const KEY_DELETE: u16 = 0x000E;
pub const KEY_INTERRUPT: u16 = 0x000F;
pub const KEY_CTRLL: u16 = 0x0010;
pub const KEY_CTRLD: u16 = 0x0011;
pub const KEY_F1: u16 = 0x0012;
/// Ctrl+R (desktop restart), appended after the F1..F12 range.
pub const KEY_CTRLR: u16 = 0x001E;

/// One 8-byte wire record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawEvent {
    pub kind: u8,
    pub flags: u8,
    pub code: u16,
    pub value: u32,
}

impl RawEvent {
    pub const SIZE: usize = 8;

    pub fn from_bytes(bytes: &[u8; Self::SIZE]) -> Self {
        Self {
            kind: bytes[0],
            flags: bytes[1],
            code: u16::from_le_bytes([bytes[2], bytes[3]]),
            value: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
}

/// Decodes wire records into desktop events and keeps the relative position.
pub struct InputDecoder {
    screen: (i32, i32),
    pointer: (i32, i32),
}

impl InputDecoder {
    pub fn new(screen: (i32, i32)) -> Self {
        Self {
            screen,
            pointer: (0, 0),
        }
    }

    pub fn pointer(&self) -> (i32, i32) {
        self.pointer
    }

    pub fn feed(&mut self, event: RawEvent) -> Option<InputEvent> {
        match event.kind {
            KIND_KEY => self.key(event),
            KIND_MOVE => self.pointer_event(event),
            KIND_BUTTON => {
                // Button ids: 0 left, 1 right, 2 middle. The surface wire
                // uses a bitmask (1/2/4) built by the DE.
                if event.code <= 2 {
                    Some(InputEvent::PointerButton {
                        button: event.code as u8,
                        pressed: event.flags & 1 != 0,
                    })
                } else {
                    None
                }
            }
            KIND_WHEEL => Some(InputEvent::PointerWheel {
                // The wire carries the delta as a sign-extended `i8`.
                delta: event.value as i8 as i32,
            }),
            _ => None,
        }
    }

    fn key(&mut self, event: RawEvent) -> Option<InputEvent> {
        let key = match event.code {
            KEY_CHAR => Key::Char(char::from_u32(event.value)?),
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
            KEY_PAGEUP => Key::PageUp,
            KEY_PAGEDOWN => Key::PageDown,
            KEY_DELETE => Key::Delete,
            KEY_INTERRUPT => Key::Interrupt,
            KEY_CTRLL => Key::CtrlL,
            KEY_CTRLD => Key::CtrlD,
            KEY_CTRLR => Key::CtrlR,
            KEY_F1..=0x001D => Key::F((event.code - KEY_F1 + 1) as u8),
            _ => return None,
        };
        if event.flags & 1 != 0 {
            Some(InputEvent::Key(key))
        } else {
            Some(InputEvent::KeyRelease(key))
        }
    }

    fn pointer_event(&mut self, event: RawEvent) -> Option<InputEvent> {
        let low = (event.value & 0xFFFF) as u16;
        let high = (event.value >> 16) as u16;
        if event.flags & 1 != 0 {
            // Absolute coordinates are already pixels (0..=65535).
            self.pointer.0 = (low as i32).min(self.screen.0.saturating_sub(1));
            self.pointer.1 = (high as i32).min(self.screen.1.saturating_sub(1));
        } else {
            let dx = low as i16 as i32;
            let dy = high as i16 as i32;
            self.pointer.0 = (self.pointer.0 + dx).clamp(0, self.screen.0.saturating_sub(1));
            self.pointer.1 = (self.pointer.1 + dy).clamp(0, self.screen.1.saturating_sub(1));
        }
        Some(InputEvent::PointerMove {
            x: self.pointer.0,
            y: self.pointer.1,
        })
    }
}
