//! HID boot-protocol keyboard parser.

use rkos_terminal::Key;

use crate::keymap::usage_to_key;
use crate::{Event, Events, KeyEvent, Modifiers};

/// Length of a boot keyboard report (8 bytes, no report ID).
pub const BOOT_REPORT_LEN: usize = 8;

/// Maximum number of simultaneous usages in a boot report.
const MAX_KEYS: usize = 6;

/// A key array slot of `0x01` means "ghost/rollover error".
const ROLLOVER_USAGE: u8 = 0x01;

#[derive(Clone, Copy, Debug)]
struct PressedKey {
    usage: u8,
    /// The `Key` produced on press, reused for the release so Shift changes in
    /// between cannot turn `A` into `a` (and vice versa).
    key: Key,
}

impl PressedKey {
    const EMPTY: PressedKey = PressedKey {
        usage: 0,
        key: Key::Unknown,
    };
}

/// Boot-protocol keyboard (8-byte reports, diffed against the previous one).
///
/// The parser only emits transitions: a usage that stays in the report does
/// not produce repeated presses (boot keyboards do not auto-repeat; the host
/// does). Releases reuse the `Key` that was emitted on press.
#[derive(Clone, Debug)]
pub struct HidBootKeyboard {
    modifiers: Modifiers,
    pressed: [PressedKey; MAX_KEYS],
    rollover: bool,
    reports: u32,
}

impl HidBootKeyboard {
    /// A keyboard with no keys down.
    pub const fn new() -> Self {
        Self {
            modifiers: Modifiers::from_bits(0),
            pressed: [PressedKey::EMPTY; MAX_KEYS],
            rollover: false,
            reports: 0,
        }
    }

    /// Parse one 8-byte boot report, appending transitions to `out`.
    ///
    /// Reports shorter than 8 bytes are ignored; longer reports (with a report
    /// ID or vendor padding) use the first 8 bytes as the boot report.
    pub fn feed(&mut self, report: &[u8], out: &mut Events) {
        if report.len() < BOOT_REPORT_LEN {
            return;
        }
        self.reports = self.reports.wrapping_add(1);

        let modifiers = Modifiers::from_bits(report[0]);
        let mut usages = [0u8; MAX_KEYS];
        usages.copy_from_slice(&report[2..8]);
        self.modifiers = modifiers;

        // Rollover: the device cannot tell which keys are down. Release
        // everything we tracked instead of inventing a press for usage 0x01.
        if usages.iter().any(|&usage| usage == ROLLOVER_USAGE) {
            self.rollover = true;
            self.release_all(out);
            return;
        }
        self.rollover = false;

        // Releases first (virtio-input order).
        for slot in 0..MAX_KEYS {
            let pressed = self.pressed[slot];
            if pressed.usage != 0 && !usages.contains(&pressed.usage) {
                out.push(Event::Key(KeyEvent {
                    key: pressed.key,
                    pressed: false,
                }));
                self.pressed[slot] = PressedKey::EMPTY;
            }
        }

        // Then newly pressed usages, de-duplicated inside the report.
        for &usage in usages.iter() {
            if usage == 0 || usage == ROLLOVER_USAGE || is_modifier_usage(usage) {
                continue;
            }
            if self.pressed.iter().any(|pressed| pressed.usage == usage) {
                continue;
            }
            let Some(key) = usage_to_key(usage, modifiers.shift(), modifiers.ctrl()) else {
                continue;
            };
            let Some(slot) = self.pressed.iter().position(|pressed| pressed.usage == 0) else {
                // Six slots are already used (cannot happen with a valid boot
                // report, but never panic on a broken one).
                break;
            };
            self.pressed[slot] = PressedKey { usage, key };
            out.push(Event::Key(KeyEvent { key, pressed: true }));
        }
    }

    /// Current modifier state.
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// `true` when the last report signalled a rollover/ghost error.
    pub fn rollover(&self) -> bool {
        self.rollover
    }

    /// Number of usages currently held.
    pub fn pressed_count(&self) -> usize {
        self.pressed
            .iter()
            .filter(|pressed| pressed.usage != 0)
            .count()
    }

    /// Number of non-empty reports parsed.
    pub fn reports(&self) -> u32 {
        self.reports
    }

    fn release_all(&mut self, out: &mut Events) {
        for slot in 0..MAX_KEYS {
            let pressed = self.pressed[slot];
            if pressed.usage != 0 {
                out.push(Event::Key(KeyEvent {
                    key: pressed.key,
                    pressed: false,
                }));
                self.pressed[slot] = PressedKey::EMPTY;
            }
        }
    }
}

impl Default for HidBootKeyboard {
    fn default() -> Self {
        Self::new()
    }
}

fn is_modifier_usage(usage: u8) -> bool {
    (0xE0..=0xE7).contains(&usage)
}
