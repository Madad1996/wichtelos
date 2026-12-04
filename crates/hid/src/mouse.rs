//! HID relative mouse parser (3-4 byte boot reports).

use crate::{Event, Events, PointerEvent};

/// Minimum report length: buttons + dx + dy.
pub const MIN_REPORT_LEN: usize = 3;

const BTN_LEFT: u8 = 0x01;

/// Relative mouse report:
///
/// ```text
/// byte 0      buttons (bit0 left, bit1 right, bit2 middle)
/// byte 1      dx, signed i8
/// byte 2      dy, signed i8 (positive = down)
/// byte 3      wheel delta (i8), optional (report length 4)
/// ```
#[derive(Clone, Debug)]
pub struct HidMouse {
    screen_w: i32,
    screen_h: i32,
    pos: (i32, i32),
    buttons: u8,
    reports: u32,
}

impl HidMouse {
    /// A mouse for a `w`x`h` screen, starting at the centre.
    pub fn new(w: i32, h: i32) -> Self {
        let screen_w = w.max(1);
        let screen_h = h.max(1);
        Self {
            screen_w,
            screen_h,
            pos: (screen_w / 2, screen_h / 2),
            buttons: 0,
            reports: 0,
        }
    }

    /// Parse one report, appending `Move`/`Button`/`Wheel` events.
    ///
    /// Reports shorter than 3 bytes are ignored. The position is clamped to the
    /// screen; a relative delta of zero does not emit a `Move`.
    pub fn feed(&mut self, report: &[u8], out: &mut Events) {
        if report.len() < MIN_REPORT_LEN {
            return;
        }
        self.reports = self.reports.wrapping_add(1);

        let buttons = report[0] & 0x07;
        let dx = report[1] as i8 as i32;
        let dy = report[2] as i8 as i32;
        let x = (self.pos.0 + dx).clamp(0, self.screen_w - 1);
        let y = (self.pos.1 + dy).clamp(0, self.screen_h - 1);
        if (x, y) != self.pos {
            self.pos = (x, y);
            out.push(Event::Pointer(PointerEvent::Move { x, y }));
        }

        let left = buttons & BTN_LEFT != 0;
        let was_left = self.buttons & BTN_LEFT != 0;
        if left != was_left {
            out.push(Event::Pointer(PointerEvent::Button {
                left: true,
                pressed: left,
            }));
        }
        self.buttons = buttons;

        if let Some(&wheel) = report.get(3) {
            let delta = wheel as i8;
            if delta != 0 {
                out.push(Event::Pointer(PointerEvent::Wheel { delta }));
            }
        }
    }

    /// Current pointer position in screen pixels.
    pub fn position(&self) -> (i32, i32) {
        self.pos
    }

    /// Button state `(left, right, middle)`.
    pub fn buttons(&self) -> (bool, bool, bool) {
        (
            self.buttons & BTN_LEFT != 0,
            self.buttons & 0x02 != 0,
            self.buttons & 0x04 != 0,
        )
    }

    /// Number of parsed reports.
    pub fn reports(&self) -> u32 {
        self.reports
    }

    /// Adapt the position after a screen size change.
    pub fn set_screen_size(&mut self, w: i32, h: i32) {
        self.screen_w = w.max(1);
        self.screen_h = h.max(1);
        self.pos = (
            self.pos.0.clamp(0, self.screen_w - 1),
            self.pos.1.clamp(0, self.screen_h - 1),
        );
    }
}
