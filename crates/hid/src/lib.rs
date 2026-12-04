//! HID boot-protocol parsing for rkos.
//!
//! This crate is deliberately **hardware independent**: it turns raw HID
//! reports into the input events the rest of the system already understands
//! ([`rkos_terminal::Key`] for keys, [`PointerEvent`] for the pointer). The
//! USB/xHCI transport only has to deliver the report bytes.
//!
//! # Scope (stage 1)
//!
//! Only the **boot protocol** is implemented:
//!
//! * [`HidBootKeyboard`]: 8-byte boot keyboard report
//!   (`modifiers`, reserved, `key[6]`), no report IDs and no NKRO bitmap.
//! * [`HidTablet`]: 6-7 byte absolute pointer report
//!   (`buttons`, X/Y little endian in `0..=32767`, optional wheel byte).
//! * [`HidMouse`]: 3-4 byte boot mouse report (`buttons`, dx, dy, wheel?).
//!
//! Report-descriptor parsing (usage pages, report IDs, logical ranges, NKRO)
//! is explicitly out of scope for this stage; devices must be put into boot
//! protocol by the transport.
//!
//! # Output
//!
//! [`InputSource::feed_report`] returns a fixed-capacity [`Events`] list
//! (no allocation, no `SmallVec` dependency). [`InputSource::feed_report_with`]
//! pushes events to a callback instead, which is what the kernel will use in
//! its interrupt path. The [`wire`] module serializes events to the fixed
//! 8-byte records of `/dev/input0` (see `docs/INTERFACES.md`, section 4b); the
//! kernel only forwards bytes and the desktop process applies source policy.
//!
//! ```
//! use rkos_hid::{Event, HidBootKeyboard, InputSource};
//!
//! let mut source = InputSource::Keyboard(HidBootKeyboard::new());
//! let mut report = [0u8; 8];
//! report[2] = 0x04; // usage "a"
//! let events = source.feed_report(&report);
//! assert_eq!(events.len(), 1);
//! assert!(matches!(events.as_slice()[0], Event::Key(_)));
//! ```
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

use rkos_terminal::Key;

mod keyboard;
mod keymap;
mod mouse;
mod tablet;
pub mod wire;

#[cfg(test)]
mod tests;

pub use keyboard::HidBootKeyboard;
pub use keymap::usage_to_key;
pub use mouse::HidMouse;
pub use tablet::HidTablet;
pub use wire::{decode as decode_wire, encode as encode_wire, Source, WireEvent, EVENT_SIZE};

/// Maximum number of events one report can produce.
///
/// A boot keyboard report has at most six usage slots; the tablet/mouse add at
/// most move + button + wheel. Sixteen leaves headroom and keeps [`Events`]
/// small enough for the stack.
pub const MAX_EVENTS: usize = 16;

/// One key transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    /// Key after modifier/layout translation.
    pub key: Key,
    /// `true` = press, `false` = release.
    pub pressed: bool,
}

/// Pointer event, identical in shape to `virtio_mouse::PointerEvent` so the
/// kernel can forward HID events to the existing desktop loop without a new
/// routing path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerEvent {
    /// Absolute pointer position in screen pixels (already clamped).
    Move { x: i32, y: i32 },
    /// Left-button transition (`left` is always `true` today).
    Button { left: bool, pressed: bool },
    /// Wheel step: positive = away from the user (scroll up).
    Wheel { delta: i8 },
}

/// One event produced by a HID report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Keyboard transition.
    Key(KeyEvent),
    /// Pointer transition.
    Pointer(PointerEvent),
}

impl Event {
    const EMPTY: Event = Event::Key(KeyEvent {
        key: Key::Unknown,
        pressed: false,
    });
}

impl Event {
    /// The key event, if this is one.
    pub fn key(&self) -> Option<KeyEvent> {
        match self {
            Event::Key(event) => Some(*event),
            Event::Pointer(_) => None,
        }
    }

    /// The pointer event, if this is one.
    pub fn pointer(&self) -> Option<PointerEvent> {
        match self {
            Event::Pointer(event) => Some(*event),
            Event::Key(_) => None,
        }
    }
}

/// Fixed-capacity event list (no allocation).
#[derive(Clone, Copy)]
pub struct Events {
    buf: [Event; MAX_EVENTS],
    len: usize,
}

impl Events {
    /// An empty list.
    pub const fn new() -> Self {
        Self {
            buf: [Event::EMPTY; MAX_EVENTS],
            len: 0,
        }
    }

    /// Drop all events.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Append an event. Returns `false` when the list is full.
    pub fn push(&mut self, event: Event) -> bool {
        if self.len >= MAX_EVENTS {
            return false;
        }
        self.buf[self.len] = event;
        self.len += 1;
        true
    }

    /// Number of events.
    pub fn len(&self) -> usize {
        self.len
    }

    /// `true` when nothing was produced.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Events as a slice.
    pub fn as_slice(&self) -> &[Event] {
        &self.buf[..self.len]
    }

    /// Event iterator.
    pub fn iter(&self) -> core::slice::Iter<'_, Event> {
        self.as_slice().iter()
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

impl core::ops::Deref for Events {
    type Target = [Event];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

/// Boot-keyboard modifier state.
///
/// Bit layout of the report's first byte: `LCtrl`, `LShift`, `LAlt`, `LGui`,
/// `RCtrl`, `RShift`, `RAlt`, `RGui`. The mappings to [`Key`] follow
/// `virtio_input`: Shift selects the upper character, Ctrl produces
/// `Interrupt`/`CtrlD`/`CtrlL`, Alt/GUI are tracked but have no `Key` variant
/// of their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    bits: u8,
}

impl Modifiers {
    /// Wrap the raw modifier byte.
    pub const fn from_bits(bits: u8) -> Self {
        Self { bits }
    }

    /// Raw modifier byte.
    pub const fn bits(&self) -> u8 {
        self.bits
    }

    /// Left or right Shift.
    pub const fn shift(&self) -> bool {
        self.bits & 0x22 != 0
    }

    /// Left or right Ctrl.
    pub const fn ctrl(&self) -> bool {
        self.bits & 0x11 != 0
    }

    /// Left or right Alt.
    pub const fn alt(&self) -> bool {
        self.bits & 0x44 != 0
    }

    /// Left or right GUI (Windows/Command).
    pub const fn gui(&self) -> bool {
        self.bits & 0x88 != 0
    }
}

/// One HID report source with its own parser state.
///
/// The kernel creates one variant per xHCI interrupt endpoint and calls
/// [`InputSource::feed_report_with`] for every INTERRUPT-IN packet.
#[derive(Clone, Debug)]
pub enum InputSource {
    /// Boot-protocol keyboard (8-byte reports).
    Keyboard(HidBootKeyboard),
    /// Absolute pointer / tablet.
    Tablet(HidTablet),
    /// Relative mouse.
    Mouse(HidMouse),
}

impl InputSource {
    /// Parse one report and return the resulting events.
    pub fn feed_report(&mut self, report: &[u8]) -> Events {
        let mut events = Events::new();
        match self {
            InputSource::Keyboard(keyboard) => keyboard.feed(report, &mut events),
            InputSource::Tablet(tablet) => tablet.feed(report, &mut events),
            InputSource::Mouse(mouse) => mouse.feed(report, &mut events),
        }
        events
    }

    /// Parse one report and hand every event to `sink`.
    ///
    /// Allocation-free; this is the shape the kernel interrupt path will use.
    pub fn feed_report_with<F: FnMut(Event)>(&mut self, report: &[u8], mut sink: F) {
        for event in self.feed_report(report).iter() {
            sink(*event);
        }
    }
}
