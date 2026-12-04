//! QEMU `ramfb` framebuffer driver (QEMU `virt`, fw_cfg based).
//!
//! QEMU's standalone `ramfb` device (add with `-device ramfb`) publishes a
//! writable fw_cfg file named `etc/ramfb`. The guest writes a 28-byte
//! [`RamFbCfg`] structure containing the physical address, pixel format and
//! geometry of a buffer in guest RAM; QEMU then scans that buffer out as the
//! display. This is the fastest way to get real graphics on the `virt`
//! machine - no PCI, no virtio queue setup.
//!
//! # fw_cfg access
//!
//! On QEMU `virt` the fw_cfg MMIO window is at [`FW_CFG_BASE`]:
//!
//! | offset | register                                             |
//! |--------|------------------------------------------------------|
//! | `0x00` | data port (8 bytes wide, byte-granular reads)        |
//! | `0x08` | selector (16 bit, big endian)                        |
//! | `0x10` | DMA address (64 bit, big endian)                     |
//!
//! Since QEMU 2.4 the selector/data *write* path is gone ("write support
//! removed"), so the config must be written through the fw_cfg **DMA**
//! interface. The DMA access structure and the config payload are big endian
//! as well. (The bitmaps in [`RamFbCfg`] are big endian: QEMU's
//! `hw/display/ramfb.c` reads them with `be64_to_cpu`/`be32_to_cpu`, even
//! though the struct fields themselves are just `uint64_t`/`uint32_t`.)
//!
//! # Memory / cache coherency
//!
//! The framebuffer lives in an 8 MiB aligned `.bss` region inside the
//! identity-mapped kernel RAM (`0x4000_0000..0x8000_0000`), so its virtual
//! address *is* its physical address. QEMU reads guest RAM directly, therefore
//! the CPU data cache must be cleaned after drawing ([`flush`]) and around the
//! fw_cfg DMA handshake. This module uses `dc civac`/`dc ivac` by VA (the
//! mapping is Normal WBWA, inner shareable) and skips the maintenance when the
//! caches are off.
//!
//! # Runtime modes
//!
//! [`set_mode`] rewrites `etc/ramfb` with a new geometry and the same backing
//! buffer; QEMU swaps the scanout surface. [`modes`] lists the curated safe
//! modes (800x600 .. 1920x1080), [`current_mode`] reports the active one. The
//! kernel's `apply_display_mode` rebuilds its [`RawFramebuffer`] view after a
//! successful switch.
//!
//! # Limitations
//!
//! * One ramfb framebuffer, 32 bpp XRGB8888 (`XR24`), up to
//!   [`MAX_WIDTH`]x[`MAX_HEIGHT`] (1920x1080).
//! * The buffer address must be identity mapped; the driver refuses high-half
//!   aliases instead of handing QEMU a bogus physical address.
//! * The kernel heap must be initialised (the fw_cfg file-directory lookup uses
//!   a small `Vec` only in [`read_cfg_file`]).
//! * A GOP surface is fixed: the driver only knows fw_cfg/ramfb. The kernel
//!   reports `display: GOP ... (fest)` and does not call [`set_mode`] for it;
//!   [`set_mode`] returns [`RamfbError::Unsupported`] when no ramfb is active.

use alloc::vec::Vec;
use core::arch::asm;

use crate::cache::*;
use core::ptr;
use core::sync::atomic::{compiler_fence, Ordering};

use rkos_common::{FbFormat, FbInfo};

use crate::framebuffer::RawFramebuffer;

/// fw_cfg MMIO base on QEMU `virt`.
pub const FW_CFG_BASE: usize = 0x0902_0000;

const FW_CFG_DATA: usize = 0x00;
const FW_CFG_SELECTOR: usize = 0x08;
const FW_CFG_DMA: usize = 0x10;

/// fw_cfg selector of the file directory (contains name/selector/size).
const FW_CFG_FILE_DIR: u16 = 0x0019;

/// QEMU DRM fourcc `XR24` = `DRM_FORMAT_XRGB8888`.
pub const DRM_FORMAT_XRGB8888: u32 = 0x3432_5258;

/// Size of QEMU's `RAMFBCfg` structure in bytes.
pub const RAMFB_CFG_SIZE: usize = 28;

/// Default resolution used by [`init_default`].
pub const DEFAULT_WIDTH: usize = 1024;
/// Default resolution used by [`init_default`].
pub const DEFAULT_HEIGHT: usize = 768;
/// Largest framebuffer the static backing store can hold.
pub const MAX_WIDTH: usize = 1920;
/// Largest framebuffer the static backing store can hold.
pub const MAX_HEIGHT: usize = 1080;

/// fw_cfg DMA control: "operation failed".
const DMA_CTL_ERROR: u32 = 0x01;
/// fw_cfg DMA control: "write to guest memory file".
const DMA_CTL_WRITE: u32 = 0x10;
/// Bits that mark a still-running DMA operation.
const DMA_CTL_BUSY: u32 = 0x1f;

/// Number of polls before the DMA handshake is declared dead.
const DMA_TIMEOUT: u32 = 2_000_000;

/// The 28-byte configuration QEMU expects in `etc/ramfb`.
///
/// The struct is serialised manually because `#[repr(C)]` would pad it to 32
/// bytes; the fw_cfg file is exactly [`RAMFB_CFG_SIZE`] bytes long.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RamFbCfg {
    /// Physical address of the first pixel.
    pub addr: u64,
    /// DRM fourcc pixel format (see [`DRM_FORMAT_XRGB8888`]).
    pub fourcc: u32,
    /// Reserved flags (QEMU currently ignores them; zero).
    pub flags: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row stride in bytes.
    pub stride: u32,
}

impl RamFbCfg {
    /// Serialise exactly as QEMU reads it: 28 bytes, every field big endian.
    pub fn to_bytes(self) -> [u8; RAMFB_CFG_SIZE] {
        let mut out = [0u8; RAMFB_CFG_SIZE];
        out[0..8].copy_from_slice(&self.addr.to_be_bytes());
        out[8..12].copy_from_slice(&self.fourcc.to_be_bytes());
        out[12..16].copy_from_slice(&self.flags.to_be_bytes());
        out[16..20].copy_from_slice(&self.width.to_be_bytes());
        out[20..24].copy_from_slice(&self.height.to_be_bytes());
        out[24..28].copy_from_slice(&self.stride.to_be_bytes());
        out
    }

    /// Parse the 28-byte representation (used for the readback verification).
    pub fn from_bytes(bytes: &[u8; RAMFB_CFG_SIZE]) -> Self {
        let u32_at = |offset: usize| -> u32 {
            u32::from_be_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ])
        };
        let u64_at = |offset: usize| -> u64 {
            u64::from_be_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
                bytes[offset + 7],
            ])
        };
        Self {
            addr: u64_at(0),
            fourcc: u32_at(8),
            flags: u32_at(12),
            width: u32_at(16),
            height: u32_at(20),
            stride: u32_at(24),
        }
    }
}

/// Backing store for every supported mode. Page aligned: QEMU accepts any
/// host-page aligned address, and a smaller alignment keeps the kernel ELF
/// small. The largest mode (1920x1080) needs ~8 MiB.
#[repr(align(4096))]
#[allow(dead_code)]
struct FbRegion([u32; MAX_WIDTH * MAX_HEIGHT]);

// SAFETY: the region is only used through `&mut Framebuffer` once `init`
// succeeds; the kernel is single-threaded during bring-up.
static mut FB_REGION: FbRegion = FbRegion([0; MAX_WIDTH * MAX_HEIGHT]);

static mut INFO: Option<FbInfo> = None;
static mut LAST_ERROR: Option<&'static str> = None;

/// DMA access structure, 64-byte aligned so it never shares a cache line with
/// unrelated data. Fields are stored big endian in memory.
#[repr(C, align(64))]
struct DmaAccess {
    control: u32,
    length: u32,
    address: u64,
}

static mut DMA_ACCESS: DmaAccess = DmaAccess {
    control: 0,
    length: 0,
    address: 0,
};

// -- modes -------------------------------------------------------------------

/// A selectable framebuffer mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Mode {
    /// Create a mode descriptor.
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// Curated safe modes, in cycle order. All fit the static backing store.
pub const MODES: [Mode; 5] = [
    Mode::new(800, 600),
    Mode::new(1024, 768),
    Mode::new(1280, 720),
    Mode::new(1280, 800),
    Mode::new(1920, 1080),
];

// Compile-time guard: the curated list must stay inside the backing store.
const _: () = {
    let mut i = 0;
    while i < MODES.len() {
        assert!(MODES[i].width as usize <= MAX_WIDTH);
        assert!(MODES[i].height as usize <= MAX_HEIGHT);
        i += 1;
    }
};

/// The curated modes (800x600, 1024x768, 1280x720, 1280x800, 1920x1080).
pub fn modes() -> &'static [Mode] {
    &MODES
}

/// The active ramfb mode, or `None` when no ramfb is initialised.
pub fn current_mode() -> Option<Mode> {
    info().map(|info| Mode::new(info.width, info.height))
}

/// Whether a geometry fits the backing store and the ramfb constraints.
pub fn mode_supported(width: usize, height: usize) -> bool {
    width >= 320
        && height >= 200
        && width <= MAX_WIDTH
        && height <= MAX_HEIGHT
        && width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .is_some()
}

/// Errors returned by [`init`] and [`set_mode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RamfbError {
    /// No ramfb surface is active (for example a GOP-only frontend).
    Unsupported,
    /// Geometry is outside the supported/backing-store range.
    InvalidMode,
    /// The fw_cfg DMA write of `etc/ramfb` failed.
    FwCfg,
    /// The fw_cfg readback did not match the written config.
    Readback,
}

impl RamfbError {
    /// Short human-readable description (also used for [`last_error`]).
    pub const fn message(self) -> &'static str {
        match self {
            Self::Unsupported => "ramfb not active/unsupported",
            Self::InvalidMode => "unsupported framebuffer geometry",
            Self::FwCfg => "fw_cfg DMA write of etc/ramfb failed",
            Self::Readback => "etc/ramfb readback mismatch",
        }
    }
}

// -- public API --------------------------------------------------------------

/// The active framebuffer description, if [`init`] succeeded.
pub fn info() -> Option<FbInfo> {
    // SAFETY: `FbInfo` is `Copy`; the kernel is single-threaded during setup.
    unsafe { *ptr::addr_of!(INFO) }
}

/// Why the last [`init`]/[`set_mode`] failed (for the bring-up log).
pub fn last_error() -> Option<&'static str> {
    // SAFETY: `Option<&'static str>` is `Copy`; read-only accessor.
    unsafe { *ptr::addr_of!(LAST_ERROR) }
}

/// Clean the CPU data cache for the framebuffer so QEMU sees the new pixels.
///
/// Call this after drawing and before taking a screenshot / letting QEMU
/// refresh the display. The operation is a no-op if the caches are disabled.
pub fn flush(fb: &RawFramebuffer) {
    let info = fb.info();
    dc_clean_invalidate(info.addr as usize, info.mapped_bytes());
}

/// Clean the CPU data cache for one rectangle of the framebuffer.
///
/// This is the dirty-rectangle companion to [`flush`]: a compositor that only
/// copied a few changed rows hands the bounding rectangle to this function so
/// QEMU sees exactly that region and the cache maintenance stays proportional
/// to what changed. The rectangle is clipped to the surface; an empty
/// rectangle (or one completely outside) is a no-op.
pub fn flush_range(fb: &RawFramebuffer, x: usize, y: usize, width: usize, height: usize) {
    fb.flush_range(x as u32, y as u32, width as u32, height as u32);
}

/// Read an fw_cfg file into a `Vec` (uses the heap).
///
/// The data port is read byte-wise; the DMA interface is only used for writes
/// because QEMU removed selector/data writes in 2.4.
pub fn read_cfg_file(name: &str) -> Option<Vec<u8>> {
    let (selector, size) = find_file(name)?;
    if size > 64 * 1024 {
        return None;
    }
    // SAFETY: fw_cfg MMIO is mapped as Device memory by the MMU setup.
    unsafe { select(selector) };
    let mut out = Vec::with_capacity(size as usize);
    for _ in 0..size {
        // SAFETY: fw_cfg MMIO is mapped as Device memory.
        out.push(unsafe { read_data_u8() });
    }
    Some(out)
}

/// Write an fw_cfg file through the DMA interface.
///
/// The file size must match exactly (fw_cfg rejects partial writes for
/// callback-backed files).
pub fn write_cfg_file(name: &str, data: &[u8]) -> bool {
    let Some((selector, size)) = find_file(name) else {
        rkos_log::logln!("ramfb: write_cfg_file('{}') - file not found", name);
        return false;
    };
    if size as usize != data.len() || data.is_empty() {
        rkos_log::logln!(
            "ramfb: write_cfg_file('{}') - size mismatch: QEMU says {}, we have {}",
            name,
            size,
            data.len()
        );
        return false;
    }
    dma_write(selector, data)
}

/// Enable the FP/SIMD unit at EL1 (`CPACR_EL1.FPEN = 3`).
///
/// LLVM freely uses NEON for small memory copies and zero-initialisation
/// (`movi v0.2d, #0`), even in `no_std` kernel code. With `FPEN` left at zero
/// the first such instruction raises a synchronous exception with `EC=0x07`
/// ("access to SIMD/FP registers trapped"). The graphics path is the first
/// code in rkos that triggers this, so it turns the unit on before touching
/// fw_cfg or drawing.
pub fn enable_fp_simd() {
    let mut cpacr: u64;
    // SAFETY: CPACR_EL1 is writable at EL1 and controls EL1/EL0 FP/SIMD
    // trapping only; it does not remap memory or change the execution mode.
    unsafe {
        asm!("mrs {}, cpacr_el1", out(reg) cpacr, options(nostack, nomem));
        cpacr |= 0b11 << 20; // FPEN = 0b11: no FP/SIMD traps at EL0/EL1
        asm!("msr cpacr_el1, {}", "isb", in(reg) cpacr, options(nostack));
    }
}

/// Bring up ramfb with the default 1024x768 resolution.
pub fn init_default() -> Option<RawFramebuffer> {
    init(DEFAULT_WIDTH, DEFAULT_HEIGHT)
}

/// Bring up ramfb and return a drawing surface.
///
/// Returns `None` if `ramfb` is not present (missing fw_cfg file), the
/// geometry is unsupported, or the fw_cfg DMA handshake fails. The reason is
/// available through [`last_error`].
pub fn init(width: usize, height: usize) -> Option<RawFramebuffer> {
    enable_fp_simd();
    match init_inner(width, height) {
        Ok(fb) => Some(fb),
        Err(error) => {
            // SAFETY: single-threaded bring-up driver.
            unsafe { *ptr::addr_of_mut!(LAST_ERROR) = Some(error.message()) };
            rkos_log::logln!("ramfb: init failed: {}", error.message());
            None
        }
    }
}

/// Switch the active ramfb surface to `width`x`height` at runtime.
///
/// The backing buffer stays the same; only the fw_cfg geometry changes, so
/// QEMU replaces the scanout surface. The caller must rebuild its
/// [`RawFramebuffer`] view afterwards (see [`info`]). A no-op when the requested
/// mode already is active. `Unsupported` means no ramfb is active (GOP).
pub fn set_mode(width: usize, height: usize) -> Result<(), RamfbError> {
    let Some(current) = info() else {
        return Err(RamfbError::Unsupported);
    };
    if width == current.width as usize && height == current.height as usize {
        return Ok(());
    }
    match configure(width, height) {
        Ok(()) => Ok(()),
        Err(error) => {
            // SAFETY: single-threaded kernel; the driver state is not shared.
            unsafe { *ptr::addr_of_mut!(LAST_ERROR) = Some(error.message()) };
            Err(error)
        }
    }
}

fn init_inner(width: usize, height: usize) -> Result<RawFramebuffer, RamfbError> {
    configure(width, height)?;
    let info = info().ok_or(RamfbError::Unsupported)?;
    RawFramebuffer::new(info).ok_or(RamfbError::InvalidMode)
}

/// Validate, write and verify one `etc/ramfb` configuration.
fn configure(width: usize, height: usize) -> Result<(), RamfbError> {
    if !mode_supported(width, height) {
        return Err(RamfbError::InvalidMode);
    }
    // SAFETY: `FB_REGION` is a static; taking its address is sound.
    let addr = ptr::addr_of_mut!(FB_REGION) as u64;
    if addr & 3 != 0 {
        return Err(RamfbError::InvalidMode);
    }
    let bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(RamfbError::InvalidMode)?;
    if !in_ram(addr, bytes) || !identity_mapped(addr, bytes) {
        return Err(RamfbError::InvalidMode);
    }
    if find_file("etc/ramfb").is_none() {
        return Err(RamfbError::Unsupported);
    }

    let cfg = RamFbCfg {
        addr,
        fourcc: DRM_FORMAT_XRGB8888,
        flags: 0,
        width: width as u32,
        height: height as u32,
        stride: (width as u32)
            .checked_mul(4)
            .ok_or(RamfbError::InvalidMode)?,
    };
    if !write_cfg_file("etc/ramfb", &cfg.to_bytes()) {
        return Err(RamfbError::FwCfg);
    }

    // Read the config back: proves the DMA write really landed.
    match read_cfg_file("etc/ramfb") {
        Some(readback) if readback.len() == RAMFB_CFG_SIZE => {
            let mut raw = [0u8; RAMFB_CFG_SIZE];
            raw.copy_from_slice(&readback);
            if RamFbCfg::from_bytes(&raw) != cfg {
                return Err(RamfbError::Readback);
            }
        }
        _ => return Err(RamfbError::Readback),
    }

    let info = FbInfo {
        addr,
        width: width as u32,
        height: height as u32,
        stride_px: width as u32,
        format: FbFormat::Rgb32,
    };
    // SAFETY: single-threaded kernel; the driver state is not shared.
    unsafe {
        *ptr::addr_of_mut!(INFO) = Some(info);
        *ptr::addr_of_mut!(LAST_ERROR) = None;
    }
    Ok(())
}

// -- fw_cfg ------------------------------------------------------------------

#[inline]
unsafe fn read_data_u8() -> u8 {
    // SAFETY: caller guarantees the fw_cfg data port is mapped.
    unsafe { ptr::read_volatile((FW_CFG_BASE + FW_CFG_DATA) as *const u8) }
}

#[inline]
fn read_be_u16() -> u16 {
    // SAFETY: fw_cfg MMIO is mapped by the MMU setup.
    unsafe { ((read_data_u8() as u16) << 8) | (read_data_u8() as u16) }
}

#[inline]
fn read_be_u32() -> u32 {
    // SAFETY: fw_cfg MMIO is mapped by the MMU setup.
    unsafe {
        ((read_data_u8() as u32) << 24)
            | ((read_data_u8() as u32) << 16)
            | ((read_data_u8() as u32) << 8)
            | (read_data_u8() as u32)
    }
}

/// Select an fw_cfg item. The selector register is big endian.
#[inline]
unsafe fn select(selector: u16) {
    // SAFETY: caller guarantees the fw_cfg MMIO window is mapped.
    unsafe {
        ptr::write_volatile(
            (FW_CFG_BASE + FW_CFG_SELECTOR) as *mut u16,
            selector.to_be(),
        );
    }
}

/// Look up `name` in the fw_cfg file directory.
///
/// Returns `(selector, size)` as advertised by QEMU.
fn find_file(name: &str) -> Option<(u16, u32)> {
    let name = name.as_bytes();
    if name.is_empty() || name.len() > 55 {
        return None;
    }
    // SAFETY: fw_cfg MMIO is mapped as Device memory.
    unsafe { select(FW_CFG_FILE_DIR) };
    let count = read_be_u32();
    if count > 256 {
        return None;
    }
    for _ in 0..count {
        let size = read_be_u32();
        let selector = read_be_u16();
        let _reserved = read_be_u16();
        let mut entry = [0u8; 56];
        for byte in entry.iter_mut() {
            // SAFETY: fw_cfg MMIO is mapped as Device memory.
            *byte = unsafe { read_data_u8() };
        }
        let len = entry.iter().position(|&b| b == 0).unwrap_or(entry.len());
        if len == name.len() && entry.get(..len) == Some(name) {
            return Some((selector, size));
        }
    }
    None
}

/// Hand `data` to QEMU through the fw_cfg DMA interface, writing the currently
/// selected file.
fn dma_write(selector: u16, data: &[u8]) -> bool {
    if data.is_empty() || data.len() > u32::MAX as usize {
        return false;
    }
    let Some(data_pa) = to_phys(data.as_ptr() as u64) else {
        rkos_log::logln!(
            "ramfb: dma_write - cannot translate data address {:#x}",
            data.as_ptr() as u64
        );
        return false;
    };

    // SAFETY: `DMA_ACCESS` is a static owned by this driver; the kernel is
    // single-threaded during bring-up.
    unsafe {
        let dma = ptr::addr_of_mut!(DMA_ACCESS);
        (*dma).control = DMA_CTL_WRITE.to_be();
        (*dma).length = (data.len() as u32).to_be();
        (*dma).address = data_pa.to_be();
        compiler_fence(Ordering::SeqCst);

        let dma_pa = dma as u64;
        let dma_len = core::mem::size_of::<DmaAccess>();
        if !in_ram(dma_pa, dma_len) || !identity_mapped(dma_pa, dma_len) {
            return false;
        }
        dc_clean_invalidate(dma_pa as usize, dma_len);
        dc_clean_invalidate(data_pa as usize, data.len());

        select(selector);
        // The DMA address register is 64 bit big endian.
        ptr::write_volatile((FW_CFG_BASE + FW_CFG_DMA) as *mut u64, dma_pa.to_be());
        compiler_fence(Ordering::SeqCst);

        for poll in 0..DMA_TIMEOUT {
            // QEMU writes the completion status directly to guest RAM; drop the
            // possibly stale cache line before reading it.
            dc_invalidate(dma_pa as usize, dma_len);
            let control = u32::from_be(ptr::read_volatile(ptr::addr_of!((*dma).control)));
            if control & DMA_CTL_ERROR != 0 {
                rkos_log::logln!(
                    "ramfb: dma_write error after {} polls (ctrl={:#x})",
                    poll,
                    control
                );
                return false;
            }
            if control & DMA_CTL_BUSY == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        rkos_log::logln!(
            "ramfb: dma_write timeout, ctrl={:#x}",
            u32::from_be(ptr::read_volatile(ptr::addr_of!((*dma).control)))
        );
        false
    }
}

fn to_phys(addr: u64) -> Option<u64> {
    if addr == 0 || !in_ram(addr, 1) || !identity_mapped(addr, 1) {
        return None;
    }
    Some(addr)
}

/// Check that `[addr, addr+len)` is identity mapped (VA == PA).
///
/// `rkos_mm::mmu::walk` computes the offset inside a block descriptor with the
/// wrong block size (it assumes 4 KiB for a level-2 block), so only walk at
/// 2 MiB boundaries - the returned `pa` is exact there. The kernel RAM is
/// mapped with 2 MiB blocks, which is what the DMA engine and ramfb need.
fn identity_mapped(addr: u64, len: usize) -> bool {
    if !rkos_mm::mmu::is_enabled() {
        return true;
    }
    const BLOCK_2M: u64 = 2 * 1024 * 1024;
    let end = addr.saturating_add(len.max(1) as u64 - 1);
    let mut probe = addr & !(BLOCK_2M - 1);
    loop {
        match rkos_mm::mmu::walk(probe) {
            Some(walk) if walk.pa == probe => {}
            _ => return false,
        }
        if probe >= end {
            return true;
        }
        probe = probe.saturating_add(BLOCK_2M);
        if probe == 0 {
            return false;
        }
    }
}

fn in_ram(addr: u64, len: usize) -> bool {
    let end = addr.saturating_add(len as u64);
    addr >= rkos_mm::mmu::RAM_BASE && end <= rkos_mm::mmu::ram_end()
}
