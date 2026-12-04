//! HID keyboard usage (page 0x07) to [`rkos_terminal::Key`] mapping.
//!
//! The table is US-layout oriented and mirrors the virtio-input keyboard
//! driver, so a USB keyboard and a virtio keyboard produce the same `Key`
//! stream for printable characters and control combinations.

use rkos_terminal::Key;

/// Translate one HID keyboard usage to a [`Key`].
///
/// `shift` selects the upper character (US layout); `ctrl` produces the same
/// control keys as `virtio_input` (`Interrupt`, `CtrlD`, `CtrlL`) and
/// [`Key::Unknown`] for every other Ctrl combination.
///
/// Returns `None` for usages this layer does not map (Caps/Num Lock, keypad,
/// non-US keys/umlauts, modifier usages in the key array, reserved codes).
pub fn usage_to_key(usage: u8, shift: bool, ctrl: bool) -> Option<Key> {
    // Modifier usages may also appear in the key array of some devices; the
    // report's modifier byte is authoritative.
    if (0xE0..=0xE7).contains(&usage) {
        return None;
    }

    if ctrl {
        // Same convention as the virtio-input keyboard: Ctrl is consumed
        // before the character mapping.
        return Some(match usage {
            0x06 => Key::Interrupt, // C
            0x07 => Key::CtrlD,     // D
            0x0F => Key::CtrlL,     // L
            _ => Key::Unknown,
        });
    }

    let key = match usage {
        // Letters a..z / A..Z.
        0x04..=0x1D => {
            let letter = (b'a' + (usage - 0x04)) as char;
            Key::Char(if shift {
                letter.to_ascii_uppercase()
            } else {
                letter
            })
        }
        // Digits 1..0 with their shifted symbols.
        0x1E => shifted('1', '!', shift),
        0x1F => shifted('2', '@', shift),
        0x20 => shifted('3', '#', shift),
        0x21 => shifted('4', '$', shift),
        0x22 => shifted('5', '%', shift),
        0x23 => shifted('6', '^', shift),
        0x24 => shifted('7', '&', shift),
        0x25 => shifted('8', '*', shift),
        0x26 => shifted('9', '(', shift),
        0x27 => shifted('0', ')', shift),
        0x28 => Key::Enter,
        0x29 => Key::Escape,
        0x2A => Key::Backspace,
        0x2B => Key::Tab,
        0x2C => Key::Char(' '),
        0x2D => shifted('-', '_', shift),
        0x2E => shifted('=', '+', shift),
        0x2F => shifted('[', '{', shift),
        0x30 => shifted(']', '}', shift),
        0x31 => shifted('\\', '|', shift),
        // Non-US "#~" key; on a US layout this position is unused, but keeping
        // a deterministic mapping is better than dropping the character.
        0x32 => shifted('#', '~', shift),
        0x33 => shifted(';', ':', shift),
        0x34 => shifted('\'', '"', shift),
        0x35 => shifted('`', '~', shift),
        0x36 => shifted(',', '<', shift),
        0x37 => shifted('.', '>', shift),
        0x38 => shifted('/', '?', shift),
        // 0x39 Caps Lock has no Key variant; it must not produce text.
        // Function keys F1..F12.
        0x3A..=0x45 => Key::F(usage - 0x3A + 1),
        // Navigation keys.
        0x4A => Key::Home,
        0x4B => Key::PageUp,
        0x4C => Key::Delete,
        0x4D => Key::End,
        0x4E => Key::PageDown,
        0x4F => Key::Right,
        0x50 => Key::Left,
        0x51 => Key::Down,
        0x52 => Key::Up,
        // Everything else (Insert, keypad, media, non-US/umlaut usages,
        // reserved codes) is unmapped in stage 1.
        _ => return None,
    };
    Some(key)
}

const fn shifted(normal: char, upper: char, shift: bool) -> Key {
    Key::Char(if shift { upper } else { normal })
}
