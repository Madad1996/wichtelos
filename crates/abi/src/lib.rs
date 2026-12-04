//! rkos device ABI: stable constants and `repr(C)` structs shared by the
//! kernel device services, the desktop process and native rkos apps.
//!
//! Nothing in here is Linux-specific. Linux-compatible numbers live in
//! `rkos-linux-abi` and are only used by the compatibility layer.
#![no_std]

/// `ioctl` request: read the framebuffer description.
pub const RKIO_FB_INFO: u32 = 0x524b_1001;
/// `ioctl` request: read the current display mode.
pub const RKIO_FB_MODE_GET: u32 = 0x524b_1002;
/// `ioctl` request: switch the display mode (`ramfb` only).
pub const RKIO_FB_MODE_SET: u32 = 0x524b_1003;
/// `ioctl` request: flush a framebuffer range.
pub const RKIO_FB_FLUSH: u32 = 0x524b_1004;

/// `reboot(2)` command (third argument): userland soft restart.
///
/// The kernel destroys every user process except PID 1's successor, closes
/// all descriptors/sockets, resets the memfd shared-memory arena and starts
/// `/system/start` again. It never touches the machine (no PSCI reset).
pub const RK_REBOOT_CMD_USERLAND_RESTART: u64 = 0x524b_5253;

/// `ioctl` request on `/dev/kmsg`: drop all records and reset the sequence.
pub const RKIO_LOG_CLEAR: u32 = 0x524b_3001;
/// `ioctl` request on `/dev/kmsg`: append one structured userspace record.
pub const RKIO_LOG_WRITE: u32 = 0x524b_3002;

/// Syslog-style levels used by the kernel ring and `/dev/kmsg`.
pub const RKLOG_ERR: u8 = 3;
pub const RKLOG_WARN: u8 = 4;
pub const RKLOG_INFO: u8 = 6;
pub const RKLOG_DEBUG: u8 = 7;

/// 8-byte header of one `/dev/kmsg` record (little endian), followed by
/// `len` bytes of UTF-8 text.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RkLogHeader {
    /// Monotonic record sequence; 0 is never assigned.
    pub seq: u32,
    /// Low 16 bits of the monotonic timestamp (milliseconds).
    pub ts_ms: u16,
    /// One of [`RKLOG_ERR`], [`RKLOG_WARN`], [`RKLOG_INFO`], [`RKLOG_DEBUG`].
    pub level: u8,
    /// Text length in bytes (without NUL).
    pub len: u8,
}

/// Size of [`RkLogHeader`].
pub const RKLOG_HEADER_SIZE: usize = 8;

/// `ioctl` request: read the PCM stream description.
pub const RKIO_SND_INFO: u32 = 0x524b_2001;
/// `ioctl` request: set the PCM software volume (argument 0..=255).
pub const RKIO_SND_VOLUME: u32 = 0x524b_2002;

/// PCM sample format for [`RkSndInfo::format`]: signed 16-bit little endian.
pub const RKSND_FORMAT_S16_LE: u16 = 0;

/// PCM stream description returned by [`RKIO_SND_INFO`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RkSndInfo {
    /// Sample rate in Hz (48000).
    pub rate: u32,
    /// Interleaved channels (2).
    pub channels: u16,
    /// [`RKSND_FORMAT_S16_LE`].
    pub format: u16,
    /// Frames per period (1024).
    pub period_frames: u32,
    /// Frames in the device buffer (2048).
    pub buffer_frames: u32,
}

impl RkSndInfo {
    /// Bytes per frame (channels * 2).
    pub const fn frame_bytes(&self) -> usize {
        self.channels as usize * 2
    }

    /// Bytes per period.
    pub const fn period_bytes(&self) -> usize {
        self.period_frames as usize * self.frame_bytes()
    }
}

/// Pixel formats for [`RkFbInfo::format`].
pub const RKFB_FORMAT_RGB32: u32 = 0;
pub const RKFB_FORMAT_BGR32: u32 = 1;

/// Framebuffer description returned by [`RKIO_FB_INFO`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RkFbInfo {
    pub width: u32,
    pub height: u32,
    pub stride_px: u32,
    pub format: u32,
    pub addr: u64,
}

impl RkFbInfo {
    /// Bytes per row.
    pub const fn stride_bytes(&self) -> usize {
        self.stride_px as usize * 4
    }

    /// Total mapped bytes for the visible area.
    pub const fn size_bytes(&self) -> usize {
        self.stride_bytes() * self.height as usize
    }
}

/// Display mode used by [`RKIO_FB_MODE_GET`] and [`RKIO_FB_MODE_SET`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RkFbMode {
    pub width: u32,
    pub height: u32,
}

/// Error codes returned by rkos device services.
pub mod errno {
    pub const EINVAL: i32 = 22;
    pub const ENOTSUP: i32 = 95;
    pub const EIO: i32 = 5;
    pub const ENODEV: i32 = 19;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_sizes_match_the_layout() {
        let info = RkFbInfo {
            width: 1024,
            height: 768,
            stride_px: 1024,
            format: RKFB_FORMAT_RGB32,
            addr: 0x4020_0000,
        };
        assert_eq!(info.stride_bytes(), 4096);
        assert_eq!(info.size_bytes(), 4096 * 768);
        assert_eq!(core::mem::size_of::<RkFbInfo>(), 24);
        assert_eq!(core::mem::size_of::<RkFbMode>(), 8);
        let snd = RkSndInfo {
            rate: 48_000,
            channels: 2,
            format: RKSND_FORMAT_S16_LE,
            period_frames: 1024,
            buffer_frames: 2048,
        };
        assert_eq!(core::mem::size_of::<RkSndInfo>(), 16);
        assert_eq!(core::mem::size_of::<RkLogHeader>(), RKLOG_HEADER_SIZE);
        assert_eq!(snd.frame_bytes(), 4);
        assert_eq!(snd.period_bytes(), 4096);
    }

    #[test]
    fn requests_are_distinct() {
        let all = [
            RKIO_FB_INFO,
            RKIO_FB_MODE_GET,
            RKIO_FB_MODE_SET,
            RKIO_FB_FLUSH,
            RKIO_SND_INFO,
            RKIO_SND_VOLUME,
            RKIO_LOG_CLEAR,
            RKIO_LOG_WRITE,
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
            assert_eq!(a >> 24, 0x52);
        }
    }
}
