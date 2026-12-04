//! virtio-input tablet / mouse driver (DeviceID 18).
//!
//! QEMU's `-device virtio-tablet-device` is a **second** virtio-input device
//! next to the keyboard. Both use the same event queue layout
//! ([`super::virtio_input::InputEvent`], 8 bytes, little endian) and the same
//! mmio transport, so this driver reuses [`VirtioMmio`]:
//!
//! 1. [`VirtioMmio::find_named`] scans the 32 virtio-mmio slots and picks the
//!    device whose config-space name contains `"QEMU Virtio Tablet"`, skipping
//!    the keyboard. The transport claims its own static ring, so the keyboard
//!    instance keeps working.
//! 2. The absolute axis range is read from `VIRTIO_INPUT_CFG_ABS_INFO`
//!    (`select = EV_ABS (3)`, `subsel = ABS_X (0) / ABS_Y (1)`); QEMU reports
//!    0..=32767, the fallback is the same.
//! 3. Each received event is translated into a [`PointerEvent`]:
//!    `EV_ABS` values are mapped to screen pixels and emitted on `EV_SYN`,
//!    `EV_REL` deltas are applied to the current position, `EV_KEY` with
//!    `BTN_LEFT`/`BTN_RIGHT`/`BTN_MIDDLE` updates the button state and
//!    `REL_WHEEL` becomes [`PointerEvent::Wheel`].
//!
//! `poll` returns **one** event per call and never blocks. Events that arrive
//! in the same frame (two axes + button + SYN) are queued in a small fixed
//! ring inside the driver, so no heap is needed and no event is lost because
//! only one can be returned at a time.
//!
//! Logging: button and wheel events are always logged (`input: mouse ...`);
//! moves are logged at most every 250 ms to keep the serial log readable.
//! `#![no_std]`, no external crates.
use super::virtio_input::InputEvent;
use super::virtio_mmio::{self, VirtioMmio};

/// Virtio device id of an input device (keyboard/tablet/…).
pub const DEVICE_ID_INPUT: u32 = 18;

/// Number of 8-byte event buffers kept posted to the device.
pub const EVENT_BUFFERS: usize = 8;

/// Device name fragment of QEMU's virtio tablet.
pub const TABLET_NAME: &str = "QEMU Virtio Tablet";

/// Fallback absolute range when the device does not report axis info.
pub const FALLBACK_ABS_MAX: i32 = 32767;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;

const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;

const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_WHEEL: u16 = 8;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

const EVENT_SIZE: u32 = 8;

/// Maximum number of `PointerEvent`s buffered per poll cycle.
const PENDING_MAX: usize = 8;

/// Maximum number of button transitions deferred to the frame's `EV_SYN`.
const BUTTON_QUEUE: usize = 4;

/// One pointer event in screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerEvent {
    /// Absolute pointer position in pixels (already clamped to the screen).
    Move { x: i32, y: i32 },
    /// A button transition. `button` follows the rkos HID wire ids:
    /// 0 = left, 1 = right, 2 = middle.
    Button { button: u8, pressed: bool },
    /// Wheel step: positive = away from the user (scroll up).
    Wheel { delta: i8 },
}

/// 8-byte DMA buffer for one event. Cache-line aligned so that cache
/// maintenance never touches a neighbouring buffer.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct EventBuffer([u8; EVENT_SIZE as usize]);

static mut MOUSE_BUFS: [EventBuffer; EVENT_BUFFERS] = [EventBuffer([0; 8]); EVENT_BUFFERS];

fn buffer_addr(index: usize) -> u64 {
    // SAFETY: `index < EVENT_BUFFERS` is guaranteed by the callers.
    unsafe { (core::ptr::addr_of_mut!(MOUSE_BUFS) as *mut EventBuffer).add(index) as u64 }
}

fn buffer_bytes(index: usize) -> [u8; EVENT_SIZE as usize] {
    // SAFETY: `index < EVENT_BUFFERS` is guaranteed by the callers;
    // `EventBuffer` is `Copy`, so this reads a plain byte array.
    unsafe { (*(core::ptr::addr_of_mut!(MOUSE_BUFS) as *mut EventBuffer).add(index)).0 }
}

// --- virtio-input config space ------------------------------------------------

/// Read one `virtio_input_absinfo` field set (min, max, fuzz, flat, res).
///
/// The config space lives at `base + 0x100`: `select`, `subsel`, `size` (u16)
/// and `data` (the struct as little-endian `i32`s). Best effort: returns
/// `None` when the device does not report a plausible 20-byte structure.
unsafe fn read_abs_info(base: usize, axis: u16) -> Option<[i32; 5]> {
    // SAFETY: the config window is inside the identity-mapped virtio-mmio
    // region; only documented offsets are touched.
    unsafe {
        let read8 = |offset: usize| core::ptr::read_volatile((base + offset) as *const u8);
        let write8 =
            |offset: usize, value: u8| core::ptr::write_volatile((base + offset) as *mut u8, value);
        write8(0x100, virtio_mmio::VIRTIO_INPUT_CFG_ABS_INFO);
        write8(0x101, axis as u8);
        let size = read8(0x102) as usize;
        if size < 20 {
            return None;
        }
        let mut info = [0i32; 5];
        for (index, slot) in info.iter_mut().enumerate() {
            let offset = 0x108 + index * 4;
            let bytes = [
                read8(offset),
                read8(offset + 1),
                read8(offset + 2),
                read8(offset + 3),
            ];
            *slot = i32::from_le_bytes(bytes);
        }
        Some(info)
    }
}

// --- driver -------------------------------------------------------------------

/// Owns the tablet transport, its posted event buffers and the pointer state.
pub struct VirtioMouse {
    device: VirtioMmio,
    /// Descriptor id currently posted for each event buffer.
    posted: [u16; EVENT_BUFFERS],

    /// Screen size used for the absolute -> pixel mapping.
    screen_w: i32,
    screen_h: i32,
    /// Absolute axis range as reported by the device.
    abs_min: [i32; 2],
    abs_max: [i32; 2],
    /// Last raw absolute values and whether each axis was seen at least once.
    raw: [i32; 2],
    abs_seen: [bool; 2],
    /// Current pointer position in screen pixels.
    pos: (i32, i32),
    /// `true` when the device reported an absolute axis range (tablet): REL
    /// axis events are then ignored so ABS and REL can never mix.
    abs_configured: bool,
    /// Accumulated relative movement for the current frame.
    rel: [i32; 2],
    /// Accumulated wheel delta for the current frame.
    wheel: i32,
    /// Button transitions detected in the current frame (finished on `EV_SYN`).
    button_queue: [Option<(u16, bool)>; BUTTON_QUEUE],
    button_count: usize,

    /// Pointer events ready to be returned by [`VirtioMouse::poll`].
    pending: [PointerEvent; PENDING_MAX],
    pending_head: usize,
    pending_len: usize,

    left: bool,
    right: bool,
    middle: bool,

    events: u32,
    moves: u32,
    last_move_log_ms: u64,
    last_abs_log_ms: u64,
}

impl VirtioMouse {
    /// Find the virtio tablet and post all event buffers.
    ///
    /// Returns `None` when QEMU was started without `virtio-tablet-device` or
    /// the transport cannot be set up. `screen_w/screen_h` are the framebuffer
    /// dimensions used to turn absolute device values into pixels.
    ///
    /// # Safety
    ///
    /// Performs MMIO on the virtio-mmio window and writes the driver's static
    /// event buffers; the kernel is single-threaded and calls this once.
    pub unsafe fn init(screen_w: i32, screen_h: i32) -> Option<Self> {
        let mut device = VirtioMmio::find_named(DEVICE_ID_INPUT, TABLET_NAME)?;

        // Name is part of the init log (and proves the filter picked the
        // tablet, not the keyboard). QEMU includes a trailing NUL in `size`.
        let mut name = [0u8; 128];
        if let Some(len) = device.input_name(&mut name) {
            let len = name[..len]
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(len);
            let text = core::str::from_utf8(&name[..len]).unwrap_or("<non-ascii>");
            rkos_log::logln!("virtio: mouse name \"{}\"", text);
        }

        let mut abs_min = [0i32; 2];
        let mut abs_max = [FALLBACK_ABS_MAX; 2];
        let mut have_abs = true;
        for (axis, code) in [ABS_X, ABS_Y].into_iter().enumerate() {
            // SAFETY: `device.base()` is the mapped transport base.
            match unsafe { read_abs_info(device.base(), code) } {
                Some(info) if info[0] < info[1] => {
                    abs_min[axis] = info[0];
                    abs_max[axis] = info[1];
                }
                _ => {
                    have_abs = false;
                    abs_min[axis] = 0;
                    abs_max[axis] = FALLBACK_ABS_MAX;
                }
            }
        }
        if have_abs {
            rkos_log::logln!(
                "virtio: mouse abs x {}..{} y {}..{} (config)",
                abs_min[0],
                abs_max[0],
                abs_min[1],
                abs_max[1]
            );
        } else {
            rkos_log::logln!(
                "virtio: mouse abs info missing, using 0..{}",
                FALLBACK_ABS_MAX
            );
        }

        let mut posted = [u16::MAX; EVENT_BUFFERS];
        for (index, slot) in posted.iter_mut().enumerate() {
            match device.queue_add_buffer(buffer_addr(index), EVENT_SIZE, true) {
                Some(id) => *slot = id,
                None => {
                    rkos_log::logln!("virtio: mouse could not post all event buffers");
                    return None;
                }
            }
        }

        let screen_w = screen_w.max(1);
        let screen_h = screen_h.max(1);
        rkos_log::logln!(
            "virtio: mouse @ {:#x} ({} mmio, queue 0, {} event buffers, screen {}x{})",
            device.base(),
            if device.is_legacy() {
                "legacy v1"
            } else {
                "modern v2"
            },
            EVENT_BUFFERS,
            screen_w,
            screen_h
        );

        Some(Self {
            device,
            posted,
            screen_w,
            screen_h,
            // `find_named` only binds the tablet, which always has absolute
            // axes; even a missing absinfo falls back to 0..32767. REL is
            // therefore never used for this device.
            abs_configured: true,
            abs_min,
            abs_max,
            raw: [0; 2],
            abs_seen: [false; 2],
            pos: (screen_w / 2, screen_h / 2),
            rel: [0; 2],
            wheel: 0,
            button_queue: [None; BUTTON_QUEUE],
            button_count: 0,
            pending: [PointerEvent::Move { x: 0, y: 0 }; PENDING_MAX],
            pending_head: 0,
            pending_len: 0,
            left: false,
            right: false,
            middle: false,
            events: 0,
            moves: 0,
            last_move_log_ms: 0,
            last_abs_log_ms: 0,
        })
    }

    /// MMIO base of the underlying transport.
    pub fn base(&self) -> usize {
        self.device.base()
    }

    /// Absolute axis range `((x_min, x_max), (y_min, y_max))`.
    ///
    /// The kernel uses this for the boot log; the driver's public API above
    /// does not need it.
    pub fn abs_range(&self) -> ((i32, i32), (i32, i32)) {
        (
            (self.abs_min[0], self.abs_max[0]),
            (self.abs_min[1], self.abs_max[1]),
        )
    }

    /// Current pointer position in screen pixels.
    pub fn position(&self) -> (i32, i32) {
        self.pos
    }

    /// Current button state `(left, right)`.
    pub fn buttons(&self) -> (bool, bool) {
        (self.left, self.right)
    }

    /// Total number of raw (non-SYN) events seen so far.
    pub fn events_seen(&self) -> u32 {
        self.events
    }

    /// Adapt the absolute mapping after a screen size change.
    pub fn set_screen_size(&mut self, w: i32, h: i32) {
        self.screen_w = w.max(1);
        self.screen_h = h.max(1);
        if self.abs_seen[0] && self.abs_seen[1] {
            self.pos = (self.map_axis(0, self.raw[0]), self.map_axis(1, self.raw[1]));
        } else {
            self.pos = (
                self.pos.0.clamp(0, self.screen_w - 1),
                self.pos.1.clamp(0, self.screen_h - 1),
            );
        }
    }

    /// Poll one pointer event; never blocks.
    ///
    /// A frame's `EV_ABS`/`EV_REL` movement becomes a single
    /// [`PointerEvent::Move`] on `EV_SYN`; buttons are reported after that
    /// move, so a click always uses the position that was just reported.
    pub fn poll(&mut self) -> Option<PointerEvent> {
        if let Some(event) = self.pop_pending() {
            return Some(event);
        }

        // Bound the work per call: a burst of events must not spin forever.
        let mut budget = EVENT_BUFFERS * 2;
        while budget > 0 {
            budget -= 1;
            let Some((id, len)) = self.device.queue_used_pop() else {
                break;
            };

            let mut slot = None;
            for (index, posted) in self.posted.iter().enumerate() {
                if *posted == id {
                    slot = Some(index);
                    break;
                }
            }
            let Some(slot) = slot else {
                // Unknown descriptor id: ignore (already cleared in the mask).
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
                    rkos_log::logln!("virtio: mouse buffer re-post failed");
                }
            }

            if let Some(event) = event {
                self.handle_event(event);
            }
            if let Some(pending) = self.pop_pending() {
                return Some(pending);
            }
        }

        self.pop_pending()
    }

    // -- event handling ----------------------------------------------------

    fn handle_event(&mut self, event: InputEvent) {
        match event.ev_type {
            EV_SYN => self.finish_frame(),
            EV_ABS => {
                self.events = self.events.wrapping_add(1);
                let axis = match event.code {
                    ABS_X => 0,
                    ABS_Y => 1,
                    _ => return,
                };
                self.raw[axis] = event.value as i32;
                self.abs_seen[axis] = true;
                // An absolute position supersedes any relative delta that
                // arrived in the same frame.
                self.rel = [0; 2];
            }
            EV_REL => {
                self.events = self.events.wrapping_add(1);
                // A device with absolute axes uses ABS only. Mixing the two
                // (QEMU/evdev can deliver both for hybrid devices) would add
                // relative leftovers to the absolute position.
                if self.abs_configured {
                    if event.code == REL_WHEEL {
                        self.wheel += event.value as i32;
                    }
                    return;
                }
                match event.code {
                    REL_X => self.rel[0] += event.value as i32,
                    REL_Y => self.rel[1] += event.value as i32,
                    REL_WHEEL => self.wheel += event.value as i32,
                    _ => {}
                }
            }
            EV_KEY => {
                let pressed = event.value != 0;
                match event.code {
                    BTN_LEFT => {
                        if self.left != pressed {
                            self.left = pressed;
                            self.queue_button(BTN_LEFT, pressed);
                        }
                    }
                    BTN_RIGHT => {
                        if self.right != pressed {
                            self.right = pressed;
                            self.queue_button(BTN_RIGHT, pressed);
                        }
                    }
                    BTN_MIDDLE => {
                        if self.middle != pressed {
                            self.middle = pressed;
                            self.queue_button(BTN_MIDDLE, pressed);
                        }
                    }
                    _ => return,
                }
                self.events = self.events.wrapping_add(1);
            }
            _ => {}
        }
    }

    /// Apply accumulation at `EV_SYN` and enqueue the resulting events.
    fn finish_frame(&mut self) {
        let mut moved = false;

        // Absolute axes: map the last reported raw values.
        if self.abs_seen[0] && self.abs_seen[1] {
            let x = self.map_axis(0, self.raw[0]);
            let y = self.map_axis(1, self.raw[1]);
            let now = rkos_arch::timer::now_ms();
            if now.saturating_sub(self.last_abs_log_ms) >= 250 {
                self.last_abs_log_ms = now;
                rkos_log::logln!(
                    "input: abs raw=({},{}) range=({}..{},{}..{}) screen=({},{}) -> px=({},{})",
                    self.raw[0],
                    self.raw[1],
                    self.abs_min[0],
                    self.abs_max[0],
                    self.abs_min[1],
                    self.abs_max[1],
                    self.screen_w,
                    self.screen_h,
                    x,
                    y
                );
            }
            if (x, y) != self.pos {
                self.pos = (x, y);
                moved = true;
            }
        }

        // Relative fallback (virtio-mouse): deltas on top of the position.
        if self.rel[0] != 0 || self.rel[1] != 0 {
            let x = (self.pos.0 + self.rel[0]).clamp(0, self.screen_w - 1);
            let y = (self.pos.1 + self.rel[1]).clamp(0, self.screen_h - 1);
            self.rel = [0; 2];
            if (x, y) != self.pos {
                self.pos = (x, y);
                moved = true;
            }
        }

        if moved {
            let (x, y) = self.pos;
            self.push(PointerEvent::Move { x, y });
            self.moves = self.moves.wrapping_add(1);
            let now = rkos_arch::timer::now_ms();
            if self.moves == 1 || now.saturating_sub(self.last_move_log_ms) >= 250 {
                self.last_move_log_ms = now;
                rkos_log::logln!("input: mouse move x={} y={}", x, y);
            }
        }

        // Button transitions (position is now up to date).
        for index in 0..self.button_count {
            if let Some((code, pressed)) = self.button_queue[index] {
                let name = match code {
                    BTN_LEFT => "left",
                    BTN_RIGHT => "right",
                    _ => "middle",
                };
                rkos_log::logln!(
                    "input: mouse button {} {} at x={} y={}",
                    name,
                    if pressed { "pressed" } else { "released" },
                    self.pos.0,
                    self.pos.1
                );
                let button = match code {
                    BTN_LEFT => 0,
                    BTN_RIGHT => 1,
                    _ => 2,
                };
                self.push(PointerEvent::Button { button, pressed });
            }
        }
        self.button_queue = [None; BUTTON_QUEUE];
        self.button_count = 0;

        // Wheel steps accumulated in this frame.
        if self.wheel != 0 {
            let delta = self.wheel.clamp(i8::MIN as i32, i8::MAX as i32) as i8;
            self.wheel = 0;
            rkos_log::logln!("input: mouse wheel delta={}", delta);
            self.push(PointerEvent::Wheel { delta });
        }
    }

    fn queue_button(&mut self, code: u16, pressed: bool) {
        if self.button_count < BUTTON_QUEUE {
            self.button_queue[self.button_count] = Some((code, pressed));
            self.button_count += 1;
        }
    }

    /// Map one absolute device value to a pixel coordinate, clamped to the
    /// screen.
    fn map_axis(&self, axis: usize, value: i32) -> i32 {
        let size = if axis == 0 {
            self.screen_w
        } else {
            self.screen_h
        };
        let min = self.abs_min[axis];
        let max = self.abs_max[axis];
        if max <= min || size <= 1 {
            return 0;
        }
        let value = value.clamp(min, max);
        // 64-bit arithmetic: `value - min` and `size` fit, but the product is
        // kept wide so no configuration can overflow.
        //
        // QEMU/VNC encodes x as `x * 32767 / width` (integer floor), so the
        // inverse needs rounding; a plain floor would land one pixel to the
        // left/top for almost every VNC coordinate (e.g. 100 -> 99).
        let span = (max - min) as i64;
        let scaled = ((value - min) as i64 * size as i64 + span / 2) / span;
        scaled.clamp(0, (size - 1) as i64) as i32
    }

    fn push(&mut self, event: PointerEvent) {
        if self.pending_len >= PENDING_MAX {
            return;
        }
        let slot = (self.pending_head + self.pending_len) % PENDING_MAX;
        self.pending[slot] = event;
        self.pending_len += 1;
    }

    fn pop_pending(&mut self) -> Option<PointerEvent> {
        if self.pending_len == 0 {
            return None;
        }
        let event = self.pending[self.pending_head];
        self.pending_head = (self.pending_head + 1) % PENDING_MAX;
        self.pending_len -= 1;
        Some(event)
    }
}
