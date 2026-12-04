//! virtio-input keyboard driver (DeviceID 18).
//!
//! Virtio-input exposes one event queue (queue 0) and one status queue
//! (queue 1). This driver only uses queue 0: it keeps a handful of 8-byte
//! event buffers posted and polls them from [`VirtioInput::poll_event`]. Every
//! consumed buffer is immediately re-posted, so key presses are never dropped
//! because of a missing buffer.
//!
//! The Linux input event ABI is used:
//!
//! ```text
//! struct input_event { u16 type; u16 code; u32 value; }  // 8 bytes, LE
//! ```
//!
//! `EV_KEY` (type 1) with `value` 1 = down, 0 = up, 2 = auto-repeat.
//! `EV_SYN` (type 0) is ignored. A small US-layout keymap turns the Linux
//! keycodes into [`rkos_terminal::io::Key`] values, honouring Shift and
//! Ctrl+C/D/L.
//!
//! No interrupts: the caller polls from the shell's input loop. All loops are
//! bounded and the driver never panics on unknown or truncated events.
use rkos_terminal::io::Key;

use super::virtio_mmio::{self, VirtioMmio};

/// Virtio device id of an input device (keyboard/tablet/etc.).
pub const DEVICE_ID_INPUT: u32 = 18;

/// Number of pre-posted event buffers.
pub const EVENT_BUFFERS: usize = 4;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;

/// Linux `input_event` size in bytes.
const EVENT_SIZE: u32 = 8;

// Linux key codes (include/uapi/linux/input-event-codes.h).
const KEY_ESC: u16 = 1;
const KEY_MINUS: u16 = 12;
const KEY_EQUAL: u16 = 13;
const KEY_BACKSPACE: u16 = 14;
const KEY_TAB: u16 = 15;
const KEY_LEFTBRACE: u16 = 26;
const KEY_RIGHTBRACE: u16 = 27;
const KEY_ENTER: u16 = 28;
const KEY_LEFTCTRL: u16 = 29;
const KEY_SEMICOLON: u16 = 39;
const KEY_APOSTROPHE: u16 = 40;
const KEY_GRAVE: u16 = 41;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_BACKSLASH: u16 = 43;
const KEY_COMMA: u16 = 51;
const KEY_DOT: u16 = 52;
const KEY_SLASH: u16 = 53;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_SPACE: u16 = 57;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_HOME: u16 = 102;
const KEY_UP: u16 = 103;
const KEY_PAGEUP: u16 = 104;
const KEY_LEFT: u16 = 105;
const KEY_RIGHT: u16 = 106;
const KEY_END: u16 = 107;
const KEY_DOWN: u16 = 108;
const KEY_PAGEDOWN: u16 = 109;
const KEY_DELETE: u16 = 111;

// Ctrl combinations the terminal understands.
const KEY_C: u16 = 46;
const KEY_D: u16 = 32;
const KEY_L: u16 = 38;
const KEY_R: u16 = 19;

/// One raw virtio-input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    /// `EV_SYN` (0), `EV_KEY` (1), ...
    pub ev_type: u16,
    /// Linux key/axis code.
    pub code: u16,
    /// 1 = press, 0 = release, 2 = auto-repeat.
    pub value: u32,
}

impl InputEvent {
    /// `true` for a press or auto-repeat of a key.
    pub fn is_key_down(&self) -> bool {
        self.ev_type == EV_KEY && (self.value == 1 || self.value == 2)
    }
}

/// 8-byte DMA buffer for one event. Cache-line aligned so that cache
/// maintenance never touches a neighbouring buffer.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct EventBuffer([u8; EVENT_SIZE as usize]);

static mut EVENT_BUFS: [EventBuffer; EVENT_BUFFERS] = [EventBuffer([0; 8]); EVENT_BUFFERS];

fn buffer_addr(index: usize) -> u64 {
    // SAFETY: `index < EVENT_BUFFERS` is guaranteed by the callers.
    unsafe { (core::ptr::addr_of_mut!(EVENT_BUFS) as *mut EventBuffer).add(index) as u64 }
}

fn buffer_bytes(index: usize) -> [u8; EVENT_SIZE as usize] {
    // SAFETY: `index < EVENT_BUFFERS` is guaranteed by the callers;
    // `EventBuffer` is `Copy`, so this reads a plain byte array.
    unsafe { (*(core::ptr::addr_of_mut!(EVENT_BUFS) as *mut EventBuffer).add(index)).0 }
}

/// Owns the virtio-input transport and its pre-posted event buffers.
pub struct VirtioInput {
    device: VirtioMmio,
    /// Descriptor id currently posted for each event buffer.
    posted: [u16; EVENT_BUFFERS],
    shift: bool,
    ctrl: bool,
    events: u32,
}

impl VirtioInput {
    /// Find the virtio-input device, bring up queue 0 and post all buffers.
    ///
    /// With `-device virtio-keyboard-device` **and** `virtio-tablet-device`
    /// there are two id-18 devices, so the keyboard is selected by its
    /// config-space name instead of by slot order; the mouse driver picks the
    /// tablet the same way. Without a named keyboard the first input device is
    /// used (old behaviour, e.g. a tablet-only QEMU).
    ///
    /// Returns `None` when no input device is present (UART-only boot) or the
    /// transport cannot be set up.
    pub fn init() -> Option<Self> {
        let mut device = VirtioMmio::find_named(DEVICE_ID_INPUT, "Keyboard")
            .or_else(|| VirtioMmio::find(DEVICE_ID_INPUT))?;

        // Read the device name for the boot log (best effort).
        let mut name = [0u8; 64];
        if let Some(len) = device.input_name(&mut name) {
            let text = core::str::from_utf8(&name[..len]).unwrap_or("<non-ascii>");
            rkos_log::logln!("virtio: input name \"{}\"", text);
        }

        let mut posted = [u16::MAX; EVENT_BUFFERS];
        for (index, slot) in posted.iter_mut().enumerate() {
            match device.queue_add_buffer(buffer_addr(index), EVENT_SIZE, true) {
                Some(id) => *slot = id,
                None => {
                    rkos_log::logln!("virtio: keyboard could not post all event buffers");
                    return None;
                }
            }
        }

        rkos_log::logln!(
            "virtio: keyboard @ {:#x} ({} mmio, queue 0, {} event buffers)",
            device.base(),
            if device.is_legacy() {
                "legacy v1"
            } else {
                "modern v2"
            },
            EVENT_BUFFERS
        );

        Some(Self {
            device,
            posted,
            shift: false,
            ctrl: false,
            events: 0,
        })
    }

    /// MMIO base of the underlying transport.
    pub fn base(&self) -> usize {
        self.device.base()
    }

    /// Total number of non-SYN events seen so far.
    pub fn event_count(&self) -> u32 {
        self.events
    }

    /// Poll one raw event. Returns `None` if the event queue is empty.
    ///
    /// `EV_SYN` events are consumed and skipped internally, so a returned
    /// event is always meaningful. Consumed buffers are re-posted.
    pub fn poll_event(&mut self) -> Option<InputEvent> {
        // Bound the work per call: a burst of EV_SYN must not spin forever.
        let mut budget = EVENT_BUFFERS * 2;
        while budget > 0 {
            budget -= 1;
            let (id, len) = self.device.queue_used_pop()?;

            let mut slot = None;
            for (index, posted) in self.posted.iter().enumerate() {
                if *posted == id {
                    slot = Some(index);
                    break;
                }
            }
            let Some(slot) = slot else {
                // Unknown descriptor id: drop it (already removed from the
                // in-flight mask by `queue_used_pop`).
                continue;
            };

            let event = if len >= EVENT_SIZE {
                let bytes = buffer_bytes(slot);
                Some(InputEvent {
                    ev_type: u16::from_le_bytes([bytes[0], bytes[1]]),
                    code: u16::from_le_bytes([bytes[2], bytes[3]]),
                    value: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
                })
            } else {
                None
            };

            // Re-post immediately so the device always has buffers.
            match self
                .device
                .queue_add_buffer(buffer_addr(slot), EVENT_SIZE, true)
            {
                Some(new_id) => self.posted[slot] = new_id,
                None => {
                    self.posted[slot] = u16::MAX;
                    rkos_log::logln!("virtio: keyboard buffer re-post failed");
                }
            }

            if let Some(event) = event {
                self.events = self.events.wrapping_add(1);
                if event.ev_type == EV_SYN {
                    continue;
                }
                return Some(event);
            }
        }
        None
    }

    /// Poll and translate the next keyboard event into a terminal [`Key`].
    ///
    /// Modifier presses and key releases are consumed silently; the method
    /// only returns for actual key presses (or `None` when no event is
    /// pending).
    pub fn poll_key(&mut self) -> Option<Key> {
        loop {
            let event = self.poll_event()?;
            if event.ev_type != EV_KEY {
                continue;
            }
            if let Some(key) = self.translate(event) {
                // Debug line on the UART: makes browser keyboard input
                // observable in the serial log (used by the QEMU tests and by
                // the DE path, which renders the shell into a framebuffer
                // window and therefore does not echo keys to the UART).
                rkos_log::logln!(
                    "input: kbd code={} value={} key={:?}",
                    event.code,
                    event.value,
                    key
                );
                return Some(key);
            }
        }
    }

    /// Translate one `EV_KEY` event into a key **and** its transition.
    ///
    /// Unlike [`VirtioInput::poll_key`] this reports releases too, which the
    /// `/dev/input0` wire stream needs. Modifier keys are applied to the
    /// internal Shift/Ctrl state and produce no record of their own.
    pub fn key_transition(&mut self, event: InputEvent) -> Option<(Key, bool)> {
        match event.code {
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => {
                self.shift = event.value != 0;
                return None;
            }
            KEY_LEFTCTRL | KEY_RIGHTCTRL => {
                self.ctrl = event.value != 0;
                return None;
            }
            _ => {}
        }
        // 1 = press, 0 = release, 2 = auto-repeat.
        if event.value != 0 && event.value != 1 && event.value != 2 {
            return None;
        }
        let pressed = event.value != 0;
        Some((self.key_for_code(event.code), pressed))
    }

    /// Map a Linux keycode to a terminal key using the current modifiers.
    fn key_for_code(&self, code: u16) -> Key {
        // Function keys are modifier-independent: F1..F12 must reach the DE
        // (F1 = help, F2..F4 = app shortcuts) whether or not Ctrl/Shift is
        // held. Linux input codes: F1..F10 = 59..68, F11/F12 = 87/88.
        if let Some(number) = function_key(code) {
            return Key::F(number);
        }
        if self.ctrl {
            return match code {
                KEY_C => Key::Interrupt,
                KEY_D => Key::CtrlD,
                KEY_L => Key::CtrlL,
                KEY_R => Key::CtrlR,
                _ => Key::Unknown,
            };
        }
        match special_key(code) {
            Some(key) => key,
            None => match key_char(code, self.shift) {
                Some(ch) => Key::Char(ch),
                None => Key::Unknown,
            },
        }
    }

    /// Translate one `EV_KEY` event for the line editor: presses only.
    fn translate(&mut self, event: InputEvent) -> Option<Key> {
        match self.key_transition(event) {
            Some((key, true)) => Some(key),
            _ => None,
        }
    }
}

/// Map the modifier-independent Linux key codes to terminal keys.
///
/// Everything that is not handled here goes through the character keymap
/// (letters, digits, punctuation) or becomes [`Key::Unknown`]. Kept pure so the
/// fixed key table can be unit-tested on the host.
fn special_key(code: u16) -> Option<Key> {
    Some(match code {
        KEY_ENTER => Key::Enter,
        KEY_BACKSPACE => Key::Backspace,
        KEY_TAB => Key::Tab,
        KEY_ESC => Key::Escape,
        KEY_UP => Key::Up,
        KEY_DOWN => Key::Down,
        KEY_LEFT => Key::Left,
        KEY_RIGHT => Key::Right,
        KEY_HOME => Key::Home,
        KEY_END => Key::End,
        KEY_PAGEUP => Key::PageUp,
        KEY_PAGEDOWN => Key::PageDown,
        KEY_DELETE => Key::Delete,
        KEY_SPACE => Key::Char(' '),
        _ => return None,
    })
}

/// Map the Linux input codes of F1..F12 to their function-key number.
///
/// Kept separate from [`key_char`] and checked before the Ctrl branch so the
/// function keys are independent of all modifier state.
const fn function_key(code: u16) -> Option<u8> {
    match code {
        59 => Some(1),
        60 => Some(2),
        61 => Some(3),
        62 => Some(4),
        63 => Some(5),
        64 => Some(6),
        65 => Some(7),
        66 => Some(8),
        67 => Some(9),
        68 => Some(10),
        87 => Some(11),
        88 => Some(12),
        _ => None,
    }
}

/// Map a Linux key code to its unshifted and shifted US-layout character.
fn key_char(code: u16, shift: bool) -> Option<char> {
    let (normal, shifted) = match code {
        2 => ('1', '!'),
        3 => ('2', '@'),
        4 => ('3', '#'),
        5 => ('4', '$'),
        6 => ('5', '%'),
        7 => ('6', '^'),
        8 => ('7', '&'),
        9 => ('8', '*'),
        10 => ('9', '('),
        11 => ('0', ')'),
        KEY_MINUS => ('-', '_'),
        KEY_EQUAL => ('=', '+'),
        16 => ('q', 'Q'),
        17 => ('w', 'W'),
        18 => ('e', 'E'),
        19 => ('r', 'R'),
        20 => ('t', 'T'),
        21 => ('y', 'Y'),
        22 => ('u', 'U'),
        23 => ('i', 'I'),
        24 => ('o', 'O'),
        25 => ('p', 'P'),
        KEY_LEFTBRACE => ('[', '{'),
        KEY_RIGHTBRACE => (']', '}'),
        30 => ('a', 'A'),
        31 => ('s', 'S'),
        32 => ('d', 'D'),
        33 => ('f', 'F'),
        34 => ('g', 'G'),
        35 => ('h', 'H'),
        36 => ('j', 'J'),
        37 => ('k', 'K'),
        38 => ('l', 'L'),
        KEY_SEMICOLON => (';', ':'),
        KEY_APOSTROPHE => ('\'', '"'),
        KEY_GRAVE => ('`', '~'),
        KEY_BACKSLASH => ('\\', '|'),
        44 => ('z', 'Z'),
        45 => ('x', 'X'),
        46 => ('c', 'C'),
        47 => ('v', 'V'),
        48 => ('b', 'B'),
        49 => ('n', 'N'),
        50 => ('m', 'M'),
        KEY_COMMA => (',', '<'),
        KEY_DOT => ('.', '>'),
        KEY_SLASH => ('/', '?'),
        _ => return None,
    };
    Some(if shift { shifted } else { normal })
}

/// The transport this driver uses (kept as a convenience re-export).
pub use virtio_mmio::MMIO_BASE as VIRTIO_MMIO_BASE;

/// Temporary bring-up probe (stage 1): listen for keyboard events for a few
/// seconds and print every raw event on the UART.
pub fn stage1_probe() {
    let Some(mut kbd) = VirtioInput::init() else {
        rkos_log::logln!("virtio: stage1 - no input device found");
        return;
    };
    rkos_log::logln!("virtio: stage1 listening for 8 s (type over VNC now)");
    let deadline = rkos_arch::timer::now_ms().saturating_add(8000);
    let mut spins: u64 = 0;
    while rkos_arch::timer::now_ms() < deadline && spins < 800_000_000 {
        spins = spins.wrapping_add(1);
        if let Some(event) = kbd.poll_event() {
            rkos_log::logln!(
                "input: ev type={} code={} value={}",
                event.ev_type,
                event.code,
                event.value
            );
        }
        core::hint::spin_loop();
    }
    rkos_log::logln!("virtio: stage1 done, {} events", kbd.event_count());
}
