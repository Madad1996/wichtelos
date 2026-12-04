//! HID absolute pointer / tablet parser.

use crate::{Event, Events, PointerEvent};

/// Largest value of the 16-bit absolute axes (`0..=32767`).
pub const ABS_MAX: i32 = 32767;

/// Minimum report length: buttons + X + Y.
pub const MIN_REPORT_LEN: usize = 5;

/// Buttons in the first report byte.
const BTN_LEFT: u8 = 0x01;
const BTN_RIGHT: u8 = 0x02;
const BTN_MIDDLE: u8 = 0x04;

/// Absolute pointer report:
///
/// ```text
/// byte 0      buttons (bit0 left, bit1 right, bit2 middle)
/// byte 1..2   X, little endian, 0..=32767
/// byte 3..4   Y, little endian, 0..=32767
/// byte 5      wheel delta (i8), optional (report length 6)
/// byte 6      ignored padding/vendor byte (report length 7)
/// ```
#[derive(Clone, Debug)]
pub struct HidTablet {
    screen_w: i32,
    screen_h: i32,
    pos: (i32, i32),
    raw: (i32, i32),
    buttons: u8,
    reports: u32,
}

impl HidTablet {
    /// A tablet for a `w`x`h` screen. The pointer starts at the centre until
    /// the first report arrives.
    pub fn new(w: i32, h: i32) -> Self {
        let screen_w = w.max(1);
        let screen_h = h.max(1);
        Self {
            screen_w,
            screen_h,
            pos: (screen_w / 2, screen_h / 2),
            raw: (0, 0),
            buttons: 0,
            reports: 0,
        }
    }

    /// Parse one report, appending `Move`/`Button`/`Wheel` events.
    ///
    /// Reports shorter than 5 bytes are ignored. Values outside `0..=32767`
    /// are clamped (a broken device must never move the pointer off screen).
    pub fn feed(&mut self, report: &[u8], out: &mut Events) {
        if report.len() < MIN_REPORT_LEN {
            return;
        }
        self.reports = self.reports.wrapping_add(1);

        let buttons = report[0] & 0x07;
        let raw_x = i32::from(u16::from_le_bytes([report[1], report[2]]));
        let raw_y = i32::from(u16::from_le_bytes([report[3], report[4]]));
        self.raw = (raw_x, raw_y);

        let x = scale(raw_x, self.screen_w);
        let y = scale(raw_y, self.screen_h);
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

        if let Some(&wheel) = report.get(5) {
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
            self.buttons & BTN_RIGHT != 0,
            self.buttons & BTN_MIDDLE != 0,
        )
    }

    /// Number of parsed reports.
    pub fn reports(&self) -> u32 {
        self.reports
    }

    /// Adapt the mapping after a screen size change.
    pub fn set_screen_size(&mut self, w: i32, h: i32) {
        self.screen_w = w.max(1);
        self.screen_h = h.max(1);
        self.pos = (
            scale(self.raw.0, self.screen_w),
            scale(self.raw.1, self.screen_h),
        );
    }
}

/// Map a raw absolute value (`0..=32767`) to a screen pixel.
pub(crate) fn scale(value: i32, screen: i32) -> i32 {
    if screen <= 1 {
        return 0;
    }
    let value = value.clamp(0, ABS_MAX) as i64;
    let scaled = value * screen as i64 / ABS_MAX as i64;
    scaled.clamp(0, (screen - 1) as i64) as i32
}
