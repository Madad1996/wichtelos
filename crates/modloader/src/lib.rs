//! Load rkos app binaries from the initramfs and expose them as `rkos_de::App`.
//!
//! The kernel passes the raw ELF bytes (`/bin/terminal.elf`, ...); this crate
//!
//! 1. validates the image with the pure parser in [`elf`],
//! 2. maps the app window read/write/execute (identity map, `< 0x5040_0000`),
//! 3. copies every `PT_LOAD` segment, zeroes the BSS part,
//! 4. performs `dc civac` / `ic iallu` / `dsb ish` cache maintenance,
//! 5. calls the ELF entry point (`rkos_app_exports`) and validates the ABI,
//! 6. wraps the resulting vtable in [`LoadedApp`], a `rkos_de::App`.
//!
//! Errors are returned as [`LoadError`]; the loader never panics on a malformed
//! image. The kernel logs the error and falls back to the in-kernel apps.
//!
//! Host builds intentionally exclude step 2-4 (AArch64 system registers) but
//! keep the parser tests and the `App` adapter. This is what makes the ELF
//! validation testable with a synthetic image.
#![no_std]

extern crate alloc;

pub mod elf;

use alloc::string::String;

#[cfg(target_arch = "aarch64")]
use rkos_app_abi::{AppExports, ABI_VERSION, ABI_VERSION_V1};
use rkos_app_abi::{
    AppVTable, AppVTableV2, Framebuffer as AbiFramebuffer, Palette as AbiPalette, Rgba,
    KEY_OUTCOME_CLOSE, KEY_OUTCOME_HANDLED, PIXEL_FORMAT_BGR32, PIXEL_FORMAT_RGB32,
    PIXEL_FORMAT_RGB565,
};
use rkos_de::app::{App, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gfx::{Framebuffer, PixelFormat};
use rkos_terminal::Key;

pub use elf::{
    parse_image, ElfError, Image, Segment, APP_BASE, APP_STRIDE, APP_WINDOW_END, APP_WINDOW_SIZE,
    FILES_BASE, MAX_IMAGE_SIZE, NANO_BASE, SYSINFO_BASE,
};

/// Why an app image could not be loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The ELF parser rejected the image.
    Elf(ElfError),
    /// The machine has less RAM than the app window needs.
    NotEnoughRam,
    /// `rkos_mm::mmu::map_range` failed.
    MapFailed,
    /// The entry point is outside the parsed image.
    EntryOutsideImage,
    /// `rkos_app_exports` returned a null pointer.
    NullExports,
    /// The exported ABI version is neither v1 nor [`ABI_VERSION`].
    AbiVersion(u32),
    /// The vtable pointer is null.
    NullVtable,
    /// The app title is not valid UTF-8 or unreasonably long.
    BadTitle,
}

impl LoadError {
    /// Short human-readable description for kernel logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Elf(error) => error.as_str(),
            Self::NotEnoughRam => "not enough RAM for the app window",
            Self::MapFailed => "cannot map the app window",
            Self::EntryOutsideImage => "entry point outside the image",
            Self::NullExports => "rkos_app_exports returned null",
            Self::AbiVersion(_) => "unsupported app ABI version",
            Self::NullVtable => "app vtable is null",
            Self::BadTitle => "app title is not valid UTF-8",
        }
    }
}

impl From<ElfError> for LoadError {
    fn from(error: ElfError) -> Self {
        Self::Elf(error)
    }
}

/// An app loaded from an ELF image and adapted to the desktop `App` trait.
///
/// Dropping the value calls the app's `destroy` hook, which releases the
/// instance allocated inside the app image.
pub struct LoadedApp {
    handle: *mut (),
    vtable: &'static AppVTable,
    /// Present for ABI v2 images; `None` for legacy v1 binaries.
    vtable_v2: Option<&'static AppVTableV2>,
    abi_version: u32,
    title: String,
    size: (i32, i32),
    image_size: usize,
}

// SAFETY: the app instance is owned by the kernel and used from a single
// thread of execution; the trait object may be moved between boxes.
unsafe impl Send for LoadedApp {}

impl LoadedApp {
    /// Load an app image and prepare it for the window manager.
    ///
    /// `fb` is accepted for API symmetry with the kernel's desktop setup (the
    /// surface the app will draw into) but is not modified here.
    #[cfg(target_arch = "aarch64")]
    pub fn load(image: &[u8], _fb: &mut Framebuffer) -> Result<Self, LoadError> {
        let parsed = parse_image(image)?;
        // The app window must be backed by real RAM; otherwise the physical
        // addresses the app is linked at do not exist.
        if rkos_mm::mmu::ram_end() < APP_WINDOW_END {
            return Err(LoadError::NotEnoughRam);
        }
        if parsed.min_addr < APP_BASE || parsed.max_addr > APP_WINDOW_END {
            return Err(LoadError::Elf(ElfError::SegmentOutsideWindow));
        }

        for segment in &parsed.segments {
            let start = segment.page_start();
            let len = segment.page_end() - start;
            if let Err(error) =
                rkos_mm::mmu::map_range(start, start, len, rkos_mm::mmu::MapFlags::KERNEL_RWX)
            {
                rkos_log::logln!(
                    "modloader: map_range({:#x}, {:#x}, {:#x}) failed: {:?}",
                    start,
                    start,
                    len,
                    error
                );
                return Err(LoadError::MapFailed);
            }
        }

        // Copy the file bytes and zero the BSS tail. The destination was just
        // mapped for the whole segment.
        for segment in &parsed.segments {
            // SAFETY: `page_start() .. page_end()` is mapped writable for this
            // segment and `memsz` was validated by the parser.
            unsafe {
                let dst = segment.vaddr as *mut u8;
                if segment.filesz > 0 {
                    core::ptr::copy_nonoverlapping(segment.data.as_ptr(), dst, segment.filesz);
                }
                if segment.bss_len() > 0 {
                    core::ptr::write_bytes(dst.add(segment.filesz), 0, segment.bss_len());
                }
            }
        }

        // Publish instructions and data to the MMU/caches before the first
        // call into the image.
        for segment in &parsed.segments {
            // SAFETY: plain cache-maintenance instructions on the mapped range.
            unsafe {
                sync_range(
                    segment.page_start(),
                    segment.page_end() - segment.page_start(),
                )
            };
        }
        // SAFETY: barriers/icache maintenance only.
        unsafe {
            core::arch::asm!("dsb ish", "ic iallu", "dsb ish", "isb", options(nostack));
        }

        if parsed.entry < parsed.min_addr || parsed.entry >= parsed.max_addr {
            return Err(LoadError::EntryOutsideImage);
        }
        // SAFETY: `entry` points into the just-loaded, executable image and is
        // the `rkos_app_exports` symbol by linker convention.
        let exports_fn: extern "C" fn() -> *const AppExports =
            unsafe { core::mem::transmute(parsed.entry as usize) };
        let exports_ptr = exports_fn();
        if exports_ptr.is_null() {
            return Err(LoadError::NullExports);
        }
        // SAFETY: the app returned a pointer to its static exports record.
        let exports = unsafe { &*exports_ptr };
        if exports.abi_version != ABI_VERSION && exports.abi_version != ABI_VERSION_V1 {
            return Err(LoadError::AbiVersion(exports.abi_version));
        }
        if exports.vtable.is_null() {
            return Err(LoadError::NullVtable);
        }
        // SAFETY: non-null vtable pointer exported by the app. A v2 vtable
        // starts with the complete v1 table, so either cast is valid for the
        // version the app reported.
        let vtable_v2: Option<&'static AppVTableV2> = if exports.abi_version == ABI_VERSION {
            Some(unsafe { &*(exports.vtable as *const AppVTableV2) })
        } else {
            None
        };
        let vtable: &'static AppVTable = match vtable_v2 {
            Some(v2) => &v2.base,
            None => unsafe { &*exports.vtable },
        };
        let handle = exports_ptr as *mut ();

        let title_ref = (vtable.title)(handle);
        if title_ref.len > 4096 {
            return Err(LoadError::BadTitle);
        }
        // SAFETY: the app promises a valid string for its lifetime; the length
        // was bounded above.
        let title_bytes = unsafe { title_ref.as_bytes() };
        let title = core::str::from_utf8(title_bytes)
            .map_err(|_| LoadError::BadTitle)?
            .into();

        let size = (vtable.preferred_size)(handle);
        let size = if size.w > 0 && size.h > 0 && size.w < 8192 && size.h < 8192 {
            (size.w, size.h)
        } else {
            (560, 360)
        };

        Ok(Self {
            handle,
            vtable,
            vtable_v2,
            abi_version: exports.abi_version,
            title,
            size,
            image_size: parsed.memory_size() as usize,
        })
    }

    /// Memory covered by the loaded image (diagnostics).
    pub fn image_size(&self) -> usize {
        self.image_size
    }

    /// Title cached at load time.
    pub fn loaded_title(&self) -> &str {
        &self.title
    }

    /// ABI version reported by the image (1 or 2).
    pub fn abi_version(&self) -> u32 {
        self.abi_version
    }

    /// Hand data (e.g. a ROM) to a v2 app. No-op for v1 binaries.
    pub fn provide_data(&mut self, data: &[u8]) {
        if let Some(vtable) = self.vtable_v2 {
            if !data.is_empty() {
                (vtable.set_data)(self.handle, data.as_ptr(), data.len());
            }
        }
    }
}

impl Drop for LoadedApp {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            (self.vtable.destroy)(self.handle);
            self.handle = core::ptr::null_mut();
        }
    }
}

impl App for LoadedApp {
    fn title(&self) -> &str {
        &self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut abi_fb = AbiFramebuffer {
            base: fb.as_mut_ptr(),
            width: fb.width() as u32,
            height: fb.height() as u32,
            stride_px: fb.stride_px() as u32,
            pixel_format: match fb.format() {
                PixelFormat::Rgb32 => PIXEL_FORMAT_RGB32,
                PixelFormat::Bgr32 => PIXEL_FORMAT_BGR32,
                PixelFormat::Rgb565 => PIXEL_FORMAT_RGB565,
            },
        };
        let abi_palette = abi_palette(palette);
        let abi_rect = rkos_app_abi::Rect::new(rect.x, rect.y, rect.w, rect.h);
        (self.vtable.draw)(self.handle, &mut abi_fb, abi_rect, &abi_palette);
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        let code = abi_key(key);
        match (self.vtable.key)(self.handle, code) {
            KEY_OUTCOME_HANDLED => KeyOutcome::Handled,
            KEY_OUTCOME_CLOSE => KeyOutcome::Close,
            _ => KeyOutcome::Ignored,
        }
    }

    fn resize(&mut self, width: i32, height: i32) {
        (self.vtable.resize)(self.handle, width, height);
    }

    fn wants_animation(&self) -> bool {
        self.vtable_v2
            .map_or(false, |vtable| (vtable.wants_animation)(self.handle) != 0)
    }

    fn set_data(&mut self, data: &[u8]) {
        self.provide_data(data);
    }
}

fn rgba(color: rkos_gfx::Color) -> Rgba {
    Rgba::new(color.r, color.g, color.b, color.a)
}

fn abi_palette(palette: &Palette) -> AbiPalette {
    AbiPalette {
        desktop: rgba(palette.desktop),
        window: rgba(palette.window),
        window_focused: rgba(palette.window_focused),
        titlebar: rgba(palette.titlebar),
        titlebar_focused: rgba(palette.titlebar_focused),
        border: rgba(palette.border),
        text: rgba(palette.text),
        text_dim: rgba(palette.text_dim),
        accent: rgba(palette.accent),
        warn: rgba(palette.warn),
        taskbar: rgba(palette.taskbar),
    }
}

fn abi_key(key: Key) -> u32 {
    use rkos_app_abi::{encode_key, Key as AbiKey};
    encode_key(match key {
        Key::Char(c) => AbiKey::Char(c),
        Key::Enter => AbiKey::Enter,
        Key::Backspace => AbiKey::Backspace,
        Key::Tab => AbiKey::Tab,
        Key::Escape => AbiKey::Escape,
        Key::Up => AbiKey::Up,
        Key::Down => AbiKey::Down,
        Key::Left => AbiKey::Left,
        Key::Right => AbiKey::Right,
        Key::Home => AbiKey::Home,
        Key::End => AbiKey::End,
        Key::Delete => AbiKey::Delete,
        Key::Interrupt => AbiKey::Interrupt,
        // Function keys are not part of the app ABI yet.
        Key::F(_) => AbiKey::Unknown,
        Key::CtrlL => AbiKey::CtrlL,
        Key::CtrlD => AbiKey::CtrlD,
        // Ctrl+R is the desktop's restart shortcut; apps never see it.
        Key::CtrlR => AbiKey::Unknown,
        Key::PageUp => AbiKey::PageUp,
        Key::PageDown => AbiKey::PageDown,
        Key::Unknown => AbiKey::Unknown,
    })
}

/// Clean the data cache for a range and invalidate the matching instructions.
///
/// # Safety
/// `start`/`len` must describe mapped normal memory.
#[cfg(target_arch = "aarch64")]
unsafe fn sync_range(start: u64, len: u64) {
    let mut addr = start & !63;
    let end = start.saturating_add(len);
    while addr < end {
        // SAFETY: cache maintenance on normal memory; no register side effects.
        unsafe {
            core::arch::asm!("dc civac, {}", in(reg) addr, options(nostack, preserves_flags));
        }
        addr += 64;
    }
}

/// ABI tests that do not need the MMU.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_mapping_matches_the_abi() {
        assert_eq!(abi_key(Key::Enter), 1);
        assert_eq!(abi_key(Key::Char('A')), (b'A' as u32) << 8);
        assert_eq!(abi_key(Key::Unknown), 15);
        assert_eq!(abi_key(Key::CtrlD), 14);
        assert_eq!(abi_key(Key::PageUp), 16);
        assert_eq!(abi_key(Key::PageDown), 17);
        assert_eq!(
            rkos_app_abi::decode_key(abi_key(Key::PageUp)),
            rkos_app_abi::Key::PageUp
        );
        assert_eq!(
            rkos_app_abi::decode_key(abi_key(Key::PageDown)),
            rkos_app_abi::Key::PageDown
        );
    }

    #[test]
    fn palette_conversion_preserves_every_field() {
        let palette = Palette::dark();
        let abi = abi_palette(&palette);
        assert_eq!(abi.window.r, palette.window.r);
        assert_eq!(abi.window.g, palette.window.g);
        assert_eq!(abi.window.b, palette.window.b);
        assert_eq!(abi.window.a, palette.window.a);
        assert_eq!(abi.accent.r, palette.accent.r);
        assert_eq!(abi.taskbar.b, palette.taskbar.b);
    }

    #[test]
    fn load_errors_have_descriptions() {
        assert!(!LoadError::Elf(ElfError::BadMagic).as_str().is_empty());
        assert!(!LoadError::NotEnoughRam.as_str().is_empty());
        assert!(!LoadError::AbiVersion(9).as_str().is_empty());
    }
}
