//! `ioctl(2)` request numbers, argument layouts and buffer sizes.
//!
//! The syscall layer copies the userspace argument into a small stack buffer,
//! hands the **kernel address** of that buffer to
//! [`crate::FileTable::ioctl`] and copies the result back. This module is the
//! single source of truth for which requests exist and how big their buffers
//! are, so the syscall table and the VFS cannot drift apart.
//!
//! # `/dev/fb0` (rkos display ABI)
//!
//! The kernel exposes only raw display resources; mode policy lives in the
//! desktop process (`docs/STRUCTURE.md`). rkos apps use the **RKIO** numbers
//! below; the Linux fbdev requests are compatibility-only and are mapped to
//! the same internal handlers.
//!
//! | Request | Direction | Argument |
//! |---|---|---|
//! | [`RKIO_FB_INFO`] | out | [`RkFbInfo`] (24 bytes) |
//! | [`RKIO_FB_MODE_GET`] | out | [`RkFbMode`] (8 bytes) |
//! | [`RKIO_FB_MODE_SET`] | in | [`RkFbMode`] (8 bytes); rejects unsupported modes with `EINVAL`, `ENOTSUP` when the hardware (e.g. GOP) cannot change modes |
//! | [`RKIO_FB_FLUSH`] | none | ignored |
//! | [`FBIOGET_VSCREENINFO`] | out | [`FbVarScreenInfo`] (160 bytes, Linux compat) |
//! | [`FBIOGET_FSCREENINFO`] | out | [`FbFixScreenInfo`] (80 bytes, Linux compat) |
//! | [`FBIOPUT_VSCREENINFO`] | in | [`FbVarScreenInfo`] (Linux compat, maps to mode set) |
//!
//! `RkFbInfo.addr` is the physical base of the framebuffer; the process maps
//! it with `mmap(fd, length, PROT_READ|PROT_WRITE, MAP_SHARED, fd, 0)`.
//! `stride_px` is the line stride **in pixels**, `format` is one of
//! [`RK_FB_FORMAT_RGB32`] / [`RK_FB_FORMAT_BGR32`].

/// `TCGETS` (asm-generic/arm64).
pub const TCGETS: u64 = 0x5401;
/// `TCSETS`.
pub const TCSETS: u64 = 0x5402;
/// `TCSETSW`.
pub const TCSETSW: u64 = 0x5403;
/// `TCSETSF`.
pub const TCSETSF: u64 = 0x5404;
/// `TIOCGWINSZ`.
pub const TIOCGWINSZ: u64 = 0x5413;
/// `TIOCSWINSZ`.
pub const TIOCSWINSZ: u64 = 0x5414;

/// `/dev/kmsg`: drop all records and reset the sequence.
pub const RKIO_LOG_CLEAR: u64 = 0x524b_3001;
/// `/dev/kmsg`: append one UTF-8 text record.
pub const RKIO_LOG_WRITE: u64 = 0x524b_3002;
/// Fixed kernel argument buffer for [`RKIO_LOG_WRITE`] (NUL-padded text).
pub const RKIO_LOG_WRITE_SIZE: usize = 256;

// -- rkos-native display ABI (RKIO) -----------------------------------------

/// rkos: read [`RkFbInfo`]. Native request for rkos apps.
pub const RKIO_FB_INFO: u64 = 0x524b_1001;
/// rkos: read the current [`RkFbMode`].
pub const RKIO_FB_MODE_GET: u64 = 0x524b_1002;
/// rkos: switch to a new [`RkFbMode`].
pub const RKIO_FB_MODE_SET: u64 = 0x524b_1003;
/// rkos: flush caches / present the current content (non-ramfb backends).
pub const RKIO_FB_FLUSH: u64 = 0x524b_1004;

/// Legacy rkos names, kept as aliases for in-tree callers. They now carry the
/// RKIO values; the old `0x4620..` numbers are not part of the ABI anymore.
pub const FBIOGETINFO: u64 = RKIO_FB_INFO;
/// Alias for [`RKIO_FB_MODE_GET`].
pub const FBIOGETMODE: u64 = RKIO_FB_MODE_GET;
/// Alias for [`RKIO_FB_MODE_SET`].
pub const FBIOSETMODE: u64 = RKIO_FB_MODE_SET;
/// Alias for [`RKIO_FB_FLUSH`].
pub const FBIOFLUSH: u64 = RKIO_FB_FLUSH;

// -- Linux fbdev compatibility layer ----------------------------------------

/// Linux fbdev: read `fb_var_screeninfo`.
pub const FBIOGET_VSCREENINFO: u64 = 0x4600;
/// Linux fbdev: write `fb_var_screeninfo` (maps to the mode set).
pub const FBIOPUT_VSCREENINFO: u64 = 0x4601;
/// Linux fbdev: read `fb_fix_screeninfo`.
pub const FBIOGET_FSCREENINFO: u64 = 0x4602;

// -- pixel formats / limits --------------------------------------------------

/// 32-bit pixels, red in the low byte (`XRGB8888`).
pub const RK_FB_FORMAT_RGB32: u32 = 0;
/// 32-bit pixels, blue in the low byte (`XBGR8888`).
pub const RK_FB_FORMAT_BGR32: u32 = 1;
/// 16-bit `RGB565` (compatibility value).
pub const RK_FB_FORMAT_RGB565: u32 = 2;

/// Alias for [`RK_FB_FORMAT_RGB32`].
pub const FB_FORMAT_RGB32: u32 = RK_FB_FORMAT_RGB32;
/// Alias for [`RK_FB_FORMAT_BGR32`].
pub const FB_FORMAT_BGR32: u32 = RK_FB_FORMAT_BGR32;
/// Alias for [`RK_FB_FORMAT_RGB565`].
pub const FB_FORMAT_RGB565: u32 = RK_FB_FORMAT_RGB565;

/// Largest supported rkos framebuffer width.
pub const RK_FB_MAX_WIDTH: u32 = 1920;
/// Largest supported rkos framebuffer height.
pub const RK_FB_MAX_HEIGHT: u32 = 1080;
/// Backing-store/mapping limit (1920x1080, 32 bpp).
pub const RK_FB_MAX_BYTES: u64 = RK_FB_MAX_WIDTH as u64 * RK_FB_MAX_HEIGHT as u64 * 4;

// -- argument sizes ----------------------------------------------------------

/// Size of the `struct termios` buffer (`TCGETS`/`TCSETS`).
pub const TERMIOS_SIZE: usize = 36;
/// Canonicalise legacy rkos display request numbers to the RKIO block.
///
/// The old `0x4620..0x4623` numbers and the first RKIO draft `0x5200..0x5203`
/// are accepted for in-tree callers; everything else is returned unchanged.
pub const fn normalize(request: u64) -> u64 {
    match request {
        0x4620 | 0x5200 => RKIO_FB_INFO,
        0x4621 | 0x5201 => RKIO_FB_MODE_GET,
        0x4622 | 0x5202 => RKIO_FB_MODE_SET,
        0x4623 | 0x5203 => RKIO_FB_FLUSH,
        other => other,
    }
}

/// Size of `struct winsize`.
pub const WINSIZE_SIZE: usize = 8;
/// Size of [`RkFbInfo`].
pub const FB_INFO_SIZE: usize = 24;
/// Size of [`RkFbMode`].
pub const FB_MODE_SIZE: usize = 8;
/// Size of the Linux `fb_var_screeninfo` compatibility buffer.
pub const FB_VAR_SCREENINFO_SIZE: usize = 160;
/// Size of the Linux `fb_fix_screeninfo` compatibility buffer.
pub const FB_FIX_SCREENINFO_SIZE: usize = 80;

// -- rkos ABI structs --------------------------------------------------------

/// Display information returned by [`RKIO_FB_INFO`].
///
/// Layout (24 bytes, little endian, natural alignment):
///
/// | offset | size | field |
/// |---:|---:|---|
/// | 0 | 4 | `width` |
/// | 4 | 4 | `height` |
/// | 8 | 4 | `stride_px` |
/// | 12 | 4 | `format` |
/// | 16 | 8 | `addr` (physical base) |
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RkFbInfo {
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Line stride in **pixels**.
    pub stride_px: u32,
    /// Pixel format ([`RK_FB_FORMAT_RGB32`], [`RK_FB_FORMAT_BGR32`]).
    pub format: u32,
    /// Physical base address of the framebuffer.
    pub addr: u64,
}

/// Backwards-compatible alias; new code should use [`RkFbInfo`].
pub type FbInfo = RkFbInfo;

const _: () = assert!(core::mem::size_of::<RkFbInfo>() == FB_INFO_SIZE);
const _: () = assert!(core::mem::offset_of!(RkFbInfo, addr) == 16);

/// Display mode (`RKIO_FB_MODE_GET`/`RKIO_FB_MODE_SET`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RkFbMode {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Backwards-compatible alias; new code should use [`RkFbMode`].
pub type FbMode = RkFbMode;

const _: () = assert!(core::mem::size_of::<RkFbMode>() == FB_MODE_SIZE);

// -- Linux fbdev compatibility structs --------------------------------------

/// Linux `fb_bitfield`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbBitfield {
    /// Bit offset within the pixel.
    pub offset: u32,
    /// Bit length.
    pub length: u32,
    /// MSB-first flag.
    pub msb_right: u32,
}

/// Linux `fb_var_screeninfo` (160 bytes, arm64 layout).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbVarScreenInfo {
    /// Visible width.
    pub xres: u32,
    /// Visible height.
    pub yres: u32,
    /// Virtual width.
    pub xres_virtual: u32,
    /// Virtual height.
    pub yres_virtual: u32,
    /// Horizontal offset.
    pub xoffset: u32,
    /// Vertical offset.
    pub yoffset: u32,
    /// Bits per pixel.
    pub bits_per_pixel: u32,
    /// Grayscale flag.
    pub grayscale: u32,
    /// Red bitfield.
    pub red: FbBitfield,
    /// Green bitfield.
    pub green: FbBitfield,
    /// Blue bitfield.
    pub blue: FbBitfield,
    /// Transparency bitfield.
    pub transp: FbBitfield,
    /// Non-standard flag.
    pub nonstd: u32,
    /// Activation flags.
    pub activate: u32,
    /// Physical height in mm.
    pub height: u32,
    /// Physical width in mm.
    pub width: u32,
    /// Accelerator flags.
    pub accel_flags: u32,
    /// Pixel clock in ps.
    pub pixclock: u32,
    /// Left margin.
    pub left_margin: u32,
    /// Right margin.
    pub right_margin: u32,
    /// Upper margin.
    pub upper_margin: u32,
    /// Lower margin.
    pub lower_margin: u32,
    /// Horizontal sync length.
    pub hsync_len: u32,
    /// Vertical sync length.
    pub vsync_len: u32,
    /// Sync flags.
    pub sync: u32,
    /// Video mode.
    pub vmode: u32,
    /// Rotation.
    pub rotate: u32,
    /// Colorspace.
    pub colorspace: u32,
    /// Reserved.
    pub reserved: [u32; 4],
}

const _: () = assert!(core::mem::size_of::<FbVarScreenInfo>() == FB_VAR_SCREENINFO_SIZE);
const _: () = assert!(core::mem::offset_of!(FbVarScreenInfo, bits_per_pixel) == 24);

/// Linux `fb_fix_screeninfo` (80 bytes, arm64 layout).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FbFixScreenInfo {
    /// Driver identifier.
    pub id: [u8; 16],
    /// Physical start address.
    pub smem_start: u64,
    /// Length in bytes.
    pub smem_len: u32,
    /// Type.
    pub type_: u32,
    /// Auxiliary type.
    pub type_aux: u32,
    /// Visual.
    pub visual: u32,
    /// Horizontal pan step.
    pub xpanstep: u16,
    /// Vertical pan step.
    pub ypanstep: u16,
    /// Wrap step.
    pub ywrapstep: u16,
    /// Padding to keep `line_length` 4-byte aligned.
    pub _pad0: u16,
    /// Line length in bytes.
    pub line_length: u32,
    /// Padding to keep `mmio_start` 8-byte aligned.
    pub _pad1: u32,
    /// MMIO start address.
    pub mmio_start: u64,
    /// MMIO length.
    pub mmio_len: u32,
    /// Accelerator.
    pub accel: u32,
    /// Capabilities.
    pub capabilities: u32,
    /// Reserved.
    pub reserved: [u16; 2],
}

const _: () = assert!(core::mem::size_of::<FbFixScreenInfo>() == FB_FIX_SCREENINFO_SIZE);
const _: () = assert!(core::mem::offset_of!(FbFixScreenInfo, line_length) == 48);

// -- syscall helpers ---------------------------------------------------------

/// Size of the kernel argument buffer for `request`, or `None` when the
/// request is unknown (the syscall layer then returns `ENOTTY`).
pub fn buffer_len(request: u64) -> Option<usize> {
    match request {
        TCGETS | TCSETS | TCSETSW | TCSETSF => Some(TERMIOS_SIZE),
        TIOCGWINSZ | TIOCSWINSZ => Some(WINSIZE_SIZE),
        RKIO_FB_INFO => Some(FB_INFO_SIZE),
        RKIO_FB_MODE_GET | RKIO_FB_MODE_SET => Some(FB_MODE_SIZE),
        RKIO_FB_FLUSH => Some(0),
        RKIO_LOG_CLEAR => Some(0),
        RKIO_LOG_WRITE => Some(RKIO_LOG_WRITE_SIZE),
        FBIOGET_VSCREENINFO | FBIOPUT_VSCREENINFO => Some(FB_VAR_SCREENINFO_SIZE),
        FBIOGET_FSCREENINFO => Some(FB_FIX_SCREENINFO_SIZE),
        _ => None,
    }
}

/// Does the request read the argument buffer from userspace?
pub fn needs_input(request: u64) -> bool {
    matches!(
        request,
        TCSETS
            | TCSETSW
            | TCSETSF
            | TIOCSWINSZ
            | RKIO_FB_MODE_SET
            | FBIOPUT_VSCREENINFO
            | RKIO_LOG_WRITE
    )
}

/// Does the request write the argument buffer back to userspace?
pub fn needs_output(request: u64) -> bool {
    matches!(
        request,
        TCGETS
            | TIOCGWINSZ
            | RKIO_FB_INFO
            | RKIO_FB_MODE_GET
            | RKIO_FB_MODE_SET
            | FBIOGET_VSCREENINFO
            | FBIOGET_FSCREENINFO
            | FBIOPUT_VSCREENINFO
    )
}

/// Is this a framebuffer request (used to skip the console termios fallback)?
pub fn is_framebuffer(request: u64) -> bool {
    matches!(
        request,
        RKIO_FB_INFO
            | RKIO_FB_MODE_GET
            | RKIO_FB_MODE_SET
            | RKIO_FB_FLUSH
            | FBIOGET_VSCREENINFO
            | FBIOPUT_VSCREENINFO
            | FBIOGET_FSCREENINFO
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rkio_numbers_are_rkos_owned() {
        assert_eq!(RKIO_FB_INFO, 0x524b_1001);
        assert_eq!(RKIO_FB_MODE_GET, 0x524b_1002);
        assert_eq!(RKIO_FB_MODE_SET, 0x524b_1003);
        assert_eq!(RKIO_FB_FLUSH, 0x524b_1004);
        assert_ne!(RKIO_FB_INFO, FBIOGET_VSCREENINFO);
        assert_eq!(FBIOGETINFO, RKIO_FB_INFO);
        assert_eq!(FBIOGETMODE, RKIO_FB_MODE_GET);
        assert_eq!(FBIOSETMODE, RKIO_FB_MODE_SET);
        assert_eq!(FBIOFLUSH, RKIO_FB_FLUSH);
    }

    #[test]
    fn layouts_match_the_abi() {
        assert_eq!(core::mem::size_of::<RkFbInfo>(), 24);
        assert_eq!(core::mem::offset_of!(RkFbInfo, addr), 16);
        assert_eq!(core::mem::size_of::<RkFbMode>(), 8);
        assert_eq!(core::mem::size_of::<FbVarScreenInfo>(), 160);
        assert_eq!(core::mem::size_of::<FbFixScreenInfo>(), 80);
        assert_eq!(core::mem::offset_of!(FbVarScreenInfo, bits_per_pixel), 24);
        assert_eq!(core::mem::offset_of!(FbFixScreenInfo, line_length), 48);
        assert_eq!(RK_FB_MAX_BYTES, 8_294_400);
    }

    #[test]
    fn buffer_sizes_cover_every_request() {
        for request in [
            RKIO_FB_INFO,
            RKIO_FB_MODE_GET,
            RKIO_FB_MODE_SET,
            RKIO_FB_FLUSH,
            FBIOGET_VSCREENINFO,
            FBIOPUT_VSCREENINFO,
            FBIOGET_FSCREENINFO,
        ] {
            assert!(buffer_len(request).is_some(), "request {request:#x}");
            assert!(is_framebuffer(request), "request {request:#x}");
        }
        assert_eq!(buffer_len(RKIO_FB_INFO), Some(24));
        assert_eq!(buffer_len(RKIO_FB_MODE_SET), Some(8));
        assert_eq!(buffer_len(FBIOGET_VSCREENINFO), Some(160));
        assert_eq!(buffer_len(FBIOGET_FSCREENINFO), Some(80));
    }

    #[test]
    fn direction_flags_are_consistent() {
        assert!(needs_input(RKIO_FB_MODE_SET));
        assert!(!needs_input(RKIO_FB_MODE_GET));
        assert!(needs_input(FBIOPUT_VSCREENINFO));
        assert!(needs_output(RKIO_FB_INFO));
        assert!(needs_output(RKIO_FB_MODE_GET));
        assert!(needs_output(FBIOGET_VSCREENINFO));
        assert!(needs_output(FBIOGET_FSCREENINFO));
    }
}
