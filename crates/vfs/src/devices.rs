//! Kernel-provided devices exposed under `/dev`.
//!
//! The VFS deliberately knows nothing about graphics, input drivers or the
//! RTC hardware: the kernel installs a provider (implementing one of the
//! traits below) and [`crate::Vfs::mount_devfs`] exposes the nodes. The file
//! formats are raw, fixed-layout records so userland can parse them without
//! any UI policy:
//!
//! | Node | Data |
//! |---|---|
//! | `/dev/fb0` | [`FramebufferInfo`] (32 bytes) + `mmap` window |
//! | `/dev/input0` | [`InputEvent`] records (24 bytes each) |
//! | `/dev/rtc` | [`RtcTime`] (8 bytes) |
//!
//! Nothing in this module depends on `rkos-gfx`, `rkos-de` or `rkos-theme`.

use alloc::boxed::Box;
use alloc::rc::Rc;
use core::cell::RefCell;

use rkos_linux_abi::abi::Errno;

/// Size of [`FramebufferInfo`] as returned by `read()`.
pub const FRAMEBUFFER_INFO_SIZE: usize = 32;
/// Size of [`RtcTime`].
pub const RTC_TIME_SIZE: usize = 8;

/// Pixel format values (same values as `rkos_common::FrameBuffer`).
pub const PIXEL_FORMAT_RGBX: u32 = 0;
pub const PIXEL_FORMAT_BGRX: u32 = 1;
pub const PIXEL_FORMAT_RGB565: u32 = 2;

/// Raw framebuffer description exposed by `/dev/fb0`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FramebufferInfo {
    /// Physical base address (for the mmap window).
    pub base: u64,
    /// Size of the framebuffer mapping in bytes.
    pub size: u64,
    pub width: u32,
    pub height: u32,
    /// Line stride in pixels (not bytes).
    pub stride: u32,
    /// One of [`PIXEL_FORMAT_RGBX`], [`PIXEL_FORMAT_BGRX`],
    /// [`PIXEL_FORMAT_RGB565`].
    pub pixel_format: u32,
}

impl FramebufferInfo {
    /// Serialise into the 32-byte `read()` representation.
    pub fn to_bytes(self) -> [u8; FRAMEBUFFER_INFO_SIZE] {
        let mut out = [0u8; FRAMEBUFFER_INFO_SIZE];
        out[0..8].copy_from_slice(&self.base.to_le_bytes());
        out[8..16].copy_from_slice(&self.size.to_le_bytes());
        out[16..20].copy_from_slice(&self.width.to_le_bytes());
        out[20..24].copy_from_slice(&self.height.to_le_bytes());
        out[24..28].copy_from_slice(&self.stride.to_le_bytes());
        out[28..32].copy_from_slice(&self.pixel_format.to_le_bytes());
        out
    }

    /// Parse the representation returned by `read()`.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < FRAMEBUFFER_INFO_SIZE {
            return None;
        }
        Some(Self {
            base: u64::from_le_bytes(bytes[0..8].try_into().ok()?),
            size: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            width: u32::from_le_bytes(bytes[16..20].try_into().ok()?),
            height: u32::from_le_bytes(bytes[20..24].try_into().ok()?),
            stride: u32::from_le_bytes(bytes[24..28].try_into().ok()?),
            pixel_format: u32::from_le_bytes(bytes[28..32].try_into().ok()?),
        })
    }
}

/// Framebuffer provider installed by the kernel.
pub trait FramebufferDevice {
    fn info(&self) -> FramebufferInfo;

    /// Current display mode. Defaults to the mode reported by [`info`](Self::info).
    fn mode(&self) -> (u32, u32) {
        let info = self.info();
        (info.width, info.height)
    }

    /// Request a new mode. `ENOTSUP` means the hardware (e.g. GOP) cannot
    /// change modes; the caller keeps the old mode.
    fn set_mode(&mut self, _width: u32, _height: u32) -> Result<(), Errno> {
        Err(Errno::NotSupp)
    }

    /// Flush caches after userland wrote pixels (default: nothing to do).
    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }
}

/// Input provider installed by the kernel (keyboard, pointer, ...).
///
/// Events use the RKOS input framing (8-byte little-endian records, see
/// `docs/INTERFACES.md` "Input-Events"); the VFS treats them as opaque bytes.
pub trait InputDevice {
    /// Fill `out` with whole 8-byte records and return the byte count. `0`
    /// means "no event currently queued".
    fn read_event(&mut self, out: &mut [u8]) -> Result<usize, Errno>;
    /// `true` when at least one record is queued (for `poll`).
    fn poll_readable(&self) -> bool;
}

/// UTC time exposed by `/dev/rtc`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RtcTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    /// 0 = Sunday, 1 = Monday, ...
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl RtcTime {
    /// Serialise into the 8-byte read() representation.
    pub fn to_bytes(self) -> [u8; RTC_TIME_SIZE] {
        let mut out = [0u8; RTC_TIME_SIZE];
        out[0..2].copy_from_slice(&self.year.to_le_bytes());
        out[2] = self.month;
        out[3] = self.day;
        out[4] = self.weekday;
        out[5] = self.hour;
        out[6] = self.minute;
        out[7] = self.second;
        out
    }

    /// Parse a record produced by `/dev/rtc`.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < RTC_TIME_SIZE {
            return None;
        }
        Some(Self {
            year: u16::from_le_bytes([bytes[0], bytes[1]]),
            month: bytes[2],
            day: bytes[3],
            weekday: bytes[4],
            hour: bytes[5],
            minute: bytes[6],
            second: bytes[7],
        })
    }
}

/// RTC provider installed by the kernel (PL031 on QEMU virt).
pub trait RtcDevice {
    fn now(&self) -> RtcTime;
}

/// Shared framebuffer handle (single-threaded kernel).
pub type SharedFramebuffer = Rc<RefCell<Box<dyn FramebufferDevice>>>;
/// Shared input handle.
pub type SharedInput = Rc<RefCell<Box<dyn InputDevice>>>;
/// Shared RTC handle.
pub type SharedRtc = Rc<RefCell<Box<dyn RtcDevice>>>;

/// Wrap an owned framebuffer provider.
pub fn shared_framebuffer<D: FramebufferDevice + 'static>(device: D) -> SharedFramebuffer {
    Rc::new(RefCell::new(Box::new(device)))
}

/// Wrap an owned input provider.
pub fn shared_input<D: InputDevice + 'static>(device: D) -> SharedInput {
    Rc::new(RefCell::new(Box::new(device)))
}

/// Wrap an owned RTC provider.
pub fn shared_rtc<D: RtcDevice + 'static>(device: D) -> SharedRtc {
    Rc::new(RefCell::new(Box::new(device)))
}
