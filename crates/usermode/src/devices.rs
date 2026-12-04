//! Userland device ABI for `/dev/fb0` and `/dev/input0`.
//!
//! The kernel exposes the firmware/ramfb framebuffer as a **raw memory
//! mapping** and input as a **fixed 8-byte record stream**. No drawing, no
//! window policy and no theme types are involved.
//!
//! # `/dev/fb0` (canonical `rkos-linux-abi::ioctl` ABI)
//!
//! `open("/dev/fb0", O_RDWR)` then `mmap(NULL, stride_px*height*4, PROT_READ |
//! PROT_WRITE, MAP_SHARED, fd, 0)`. `ioctl(fd, FBIOGETINFO, &mut FbInfo)`
//! returns [`FbInfo`] (24 bytes); `FBIOGETMODE`/`FBIOSETMODE` read/switch the
//! display mode; `FBIOFLUSH` cleans the CPU caches after drawing.
//!
//! Write access is granted only to the desktop/init process; every other
//! process gets `EACCES` for a writable open or `PROT_WRITE` mmap and may map
//! the surface read-only.
//!
//! # `/dev/input0`
//!
//! `read(fd, buf, n)` returns one or more complete 8-byte records (the
//! `rkos_hid::wire` format); `n` should be a multiple of 8. With `O_NONBLOCK`
//! an empty queue returns `EAGAIN`; a blocking read waits for the next event.

/// Pseudo file descriptor of `/dev/fb0` (above the VFS range used by files).
pub const FB0_FD: i32 = 1000;
/// Pseudo file descriptor of `/dev/input0`.
pub const INPUT0_FD: i32 = 1001;
/// Pseudo file descriptor of `/dev/snd`.
pub const SND0_FD: i32 = 1002;

// Canonical rkos display ABI (single source of truth: `rkos-linux-abi`).
pub use rkos_linux_abi::ioctl::{
    FbFixScreenInfo, FbInfo, FbMode, FbVarScreenInfo, FBIOFLUSH, FBIOGETINFO, FBIOGETMODE,
    FBIOGET_FSCREENINFO, FBIOGET_VSCREENINFO, FBIOPUT_VSCREENINFO, FBIOSETMODE,
    FB_FIX_SCREENINFO_SIZE, FB_FORMAT_BGR32, FB_FORMAT_RGB32, FB_FORMAT_RGB565, FB_INFO_SIZE,
    FB_MODE_SIZE, FB_VAR_SCREENINFO_SIZE,
};
// Canonical mmap bits.
pub use rkos_linux_abi::mmap::{
    MAP_ANONYMOUS, MAP_FIXED, MAP_SHARED, PROT_EXEC, PROT_READ, PROT_WRITE,
};

/// `open` flags used by the device service.
pub const O_ACCMODE: u32 = 3;
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_NONBLOCK: u32 = 0o4000;
/// `POLLIN` (alias of `rkos_linux_abi::poll::POLLIN`).
pub const POLLIN: i16 = 1;

/// Byte length of the visible framebuffer (`stride_px * height * 4`).
pub fn framebuffer_len(info: &FbInfo) -> u64 {
    info.stride_px as u64 * info.height as u64 * 4
}

// Wire record kinds (same values as `rkos_hid::wire`).
pub const KIND_KEY: u8 = 0x01;
pub const KIND_MOVE: u8 = 0x02;
pub const KIND_BUTTON: u8 = 0x03;
pub const KIND_WHEEL: u8 = 0x04;

// Key codes (same values as `rkos_hid::wire`).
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
pub const KEY_DELETE: u16 = 0x000E;
pub const KEY_INTERRUPT: u16 = 0x000F;
pub const KEY_CTRL_L: u16 = 0x0010;
pub const KEY_CTRL_D: u16 = 0x0011;
pub const KEY_F1: u16 = 0x0012;
/// Ctrl+R (desktop restart). Appended after F12 (0x001D) so the F-key range
/// keeps its ABI numbering.
pub const KEY_CTRL_R: u16 = 0x001E;

// Pointer buttons.
pub const BUTTON_LEFT: u16 = 0;
pub const BUTTON_RIGHT: u16 = 1;
pub const BUTTON_MIDDLE: u16 = 2;

/// Size of one `/dev/input0` record: **8 bytes**, the `rkos_hid::wire` ABI.
pub const INPUT_EVENT_SIZE: usize = 8;

/// One `/dev/input0` record (little endian, 8 bytes).
///
/// | offset | field |
/// |---|---|
/// | 0 | `kind` ([`KIND_KEY`], [`KIND_MOVE`], [`KIND_BUTTON`], [`KIND_WHEEL`]) |
/// | 1 | `flags` (bit0 pressed/absolute, bits 4-5 source) |
/// | 2 | `code` (key/button code) |
/// | 4 | `value` (Unicode scalar, coordinates, wheel delta) |
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputEvent {
    /// Record kind.
    pub kind: u8,
    /// Pressed/absolute bit and source bits.
    pub flags: u8,
    /// Key or button code.
    pub code: u16,
    /// Payload (Unicode scalar, `x | y << 16`, wheel delta).
    pub value: u32,
}

const _: () = assert!(core::mem::size_of::<InputEvent>() == INPUT_EVENT_SIZE);

impl InputEvent {
    /// Create a record from the wire fields.
    pub const fn new(kind: u8, flags: u8, code: u16, value: u32) -> Self {
        Self {
            kind,
            flags,
            code,
            value,
        }
    }

    /// A key transition record.
    pub const fn key(key_code: u16, value: u32, pressed: bool) -> Self {
        Self {
            kind: KIND_KEY,
            flags: if pressed { 1 } else { 0 },
            code: key_code,
            value,
        }
    }

    /// Serialise to the 8-byte wire format.
    pub fn to_bytes(self) -> [u8; INPUT_EVENT_SIZE] {
        let mut bytes = [0u8; INPUT_EVENT_SIZE];
        bytes[0] = self.kind;
        bytes[1] = self.flags;
        bytes[2..4].copy_from_slice(&self.code.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.value.to_le_bytes());
        bytes
    }

    /// Parse the 8-byte wire format.
    pub fn from_bytes(bytes: &[u8; INPUT_EVENT_SIZE]) -> Self {
        Self {
            kind: bytes[0],
            flags: bytes[1],
            code: u16::from_le_bytes([bytes[2], bytes[3]]),
            value: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }

    /// `true` for a pressed key.
    pub const fn is_key_down(&self) -> bool {
        self.kind == KIND_KEY && self.flags & 1 != 0
    }
}

/// A bounded FIFO of pending input events (one per open `/dev/input0`).
#[derive(Default)]
pub struct InputQueue {
    events: alloc::collections::VecDeque<InputEvent>,
}

/// Maximum events buffered by the runner (guards against a stuck reader).
pub const INPUT_QUEUE_CAPACITY: usize = 256;

impl InputQueue {
    pub const fn new() -> Self {
        Self {
            events: alloc::collections::VecDeque::new(),
        }
    }

    /// Append an event, dropping the oldest one when the queue is full.
    pub fn push(&mut self, event: InputEvent) {
        if self.events.len() >= INPUT_QUEUE_CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// Remove the oldest event.
    pub fn pop(&mut self) -> Option<InputEvent> {
        self.events.pop_front()
    }

    /// `true` when no event is queued.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Number of queued events.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Drop all queued events.
    pub fn clear(&mut self) {
        self.events.clear();
    }
}

/// A source of input events, implemented by the kernel's virtio-input glue.
pub trait InputSource {
    /// Poll one event without blocking.
    fn poll_event(&mut self) -> Option<InputEvent>;
}
