//! Stable, C-compatible ABI between the rkos kernel and loadable app binaries.
//!
//! Every desktop application is compiled as a freestanding AArch64 `ET_EXEC`
//! ELF and linked at a fixed address. The kernel maps the image read/write/
//! execute, calls the single exported function
//!
//! ```text
//! extern "C" fn rkos_app_exports() -> *const AppExports
//! ```
//!
//! and then talks to the app exclusively through [`AppVTable`]. No Rust type
//! from `rkos-gfx`, `rkos-de` or `rkos-terminal` crosses the boundary: this
//! crate mirrors the few pieces it needs (`Rect`, `Palette`, `Framebuffer`,
//! `Key`) as plain `#[repr(C)]` data.
//!
//! # Compatibility rules
//!
//! * Never reorder or remove fields of the structs in this crate.
//! * Append new fields at the end of [`AppVTable`] / [`AppExports`].
//! * Bump [`ABI_VERSION`] whenever the meaning of a field changes; the loader
//!   rejects apps whose version does not match exactly.
//!
//! The crate is `no_std` and allocation-free (except the optional
//! [`bump`] allocator feature used by the app binaries).
#![no_std]

/// Version of the app ABI implemented by this crate.
///
/// v2 appends [`AppVTableV2`] hooks (animation and `set_data`) while keeping
/// v1 binaries loadable.
pub const ABI_VERSION: u32 = 2;

/// The first ABI version; v1 binaries carry only [`AppVTable`] (no animation
/// or data hooks) and are still loadable.
pub const ABI_VERSION_V1: u32 = 1;

/// Version string of the desktop application suite.
pub const APP_VERSION: &str = "0.2.0 (kernel)";

/// A borrowed UTF-8 string: pointer plus byte length (no NUL terminator).
///
/// The pointer stays valid for the lifetime of the app image; the kernel copies
/// the bytes immediately after the call.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StrRef {
    /// First byte of the string (`null` for an empty string).
    pub ptr: *const u8,
    /// Length in bytes, not including any terminator.
    pub len: usize,
}

impl StrRef {
    /// The empty string.
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };

    /// Borrow a `'static` string as a [`StrRef`].
    pub const fn from_static(s: &'static str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Number of bytes.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the string is empty.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// View the bytes as a slice.
    ///
    /// # Safety
    /// `ptr` must point to at least `len` initialised bytes that stay valid
    /// for the duration of the returned slice.
    pub unsafe fn as_bytes<'a>(&self) -> &'a [u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            // SAFETY: guaranteed by the caller.
            unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    /// View the string as UTF-8, returning `None` for invalid bytes.
    ///
    /// # Safety
    /// Same requirements as [`StrRef::as_bytes`].
    pub unsafe fn as_str<'a>(&self) -> Option<&'a str> {
        // SAFETY: guaranteed by the caller.
        core::str::from_utf8(unsafe { self.as_bytes() }).ok()
    }
}

impl Default for StrRef {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Width/height pair used for the preferred window size.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Size {
    pub w: i32,
    pub h: i32,
}

impl Size {
    pub const fn new(w: i32, h: i32) -> Self {
        Self { w, h }
    }
}

/// Rectangle in screen pixels, matching `rkos_de::Rect`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
}

/// One colour channel quadruple, matching `rkos_gfx::Color`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Opaque colour.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::new(r, g, b, 0xff)
    }
}

/// Colour palette handed to [`AppVTable::draw`].
///
/// The field order mirrors `rkos_de::theme::Palette`; converting between the
/// two is a pure field-by-field copy.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Palette {
    pub desktop: Rgba,
    pub window: Rgba,
    pub window_focused: Rgba,
    pub titlebar: Rgba,
    pub titlebar_focused: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub text_dim: Rgba,
    pub accent: Rgba,
    pub warn: Rgba,
    pub taskbar: Rgba,
}

/// Pixel format codes for [`Framebuffer::pixel_format`].
pub const PIXEL_FORMAT_RGB32: u32 = 0;
pub const PIXEL_FORMAT_BGR32: u32 = 1;
pub const PIXEL_FORMAT_RGB565: u32 = 2;

/// Framebuffer view handed to [`AppVTable::draw`].
///
/// Mirrors `rkos_gfx::Framebuffer`. Apps may only draw inside `width` x
/// `height`; `stride_px` is the distance between two rows in pixels.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub base: *mut u8,
    pub width: u32,
    pub height: u32,
    pub stride_px: u32,
    pub pixel_format: u32,
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self {
            base: core::ptr::null_mut(),
            width: 0,
            height: 0,
            stride_px: 0,
            pixel_format: PIXEL_FORMAT_RGB32,
        }
    }
}

/// Key event passed to [`AppVTable::key`], encoded as a `u32`.
///
/// Layout: the low byte is the tag, the upper 24 bits carry the character for
/// [`Key::Char`]. This keeps `Char('A')` = `0x0000_4100` apart from every
/// control tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
    Interrupt,
    CtrlL,
    CtrlD,
    /// Page up (scrollback/editor one page).
    PageUp,
    /// Page down.
    PageDown,
    Unknown,
}

/// Tag of [`Key::Char`] in the encoded form.
pub const KEY_TAG_CHAR: u32 = 0;
pub const KEY_TAG_ENTER: u32 = 1;
pub const KEY_TAG_BACKSPACE: u32 = 2;
pub const KEY_TAG_TAB: u32 = 3;
pub const KEY_TAG_ESCAPE: u32 = 4;
pub const KEY_TAG_UP: u32 = 5;
pub const KEY_TAG_DOWN: u32 = 6;
pub const KEY_TAG_LEFT: u32 = 7;
pub const KEY_TAG_RIGHT: u32 = 8;
pub const KEY_TAG_HOME: u32 = 9;
pub const KEY_TAG_END: u32 = 10;
pub const KEY_TAG_DELETE: u32 = 11;
pub const KEY_TAG_INTERRUPT: u32 = 12;
pub const KEY_TAG_CTRL_L: u32 = 13;
pub const KEY_TAG_CTRL_D: u32 = 14;
pub const KEY_TAG_UNKNOWN: u32 = 15;
pub const KEY_TAG_PAGE_UP: u32 = 16;
pub const KEY_TAG_PAGE_DOWN: u32 = 17;

/// Encode a key for [`AppVTable::key`].
pub const fn encode_key(key: Key) -> u32 {
    match key {
        Key::Char(c) => ((c as u32) << 8) | KEY_TAG_CHAR,
        Key::Enter => KEY_TAG_ENTER,
        Key::Backspace => KEY_TAG_BACKSPACE,
        Key::Tab => KEY_TAG_TAB,
        Key::Escape => KEY_TAG_ESCAPE,
        Key::Up => KEY_TAG_UP,
        Key::Down => KEY_TAG_DOWN,
        Key::Left => KEY_TAG_LEFT,
        Key::Right => KEY_TAG_RIGHT,
        Key::Home => KEY_TAG_HOME,
        Key::End => KEY_TAG_END,
        Key::Delete => KEY_TAG_DELETE,
        Key::Interrupt => KEY_TAG_INTERRUPT,
        Key::CtrlL => KEY_TAG_CTRL_L,
        Key::CtrlD => KEY_TAG_CTRL_D,
        Key::PageUp => KEY_TAG_PAGE_UP,
        Key::PageDown => KEY_TAG_PAGE_DOWN,
        Key::Unknown => KEY_TAG_UNKNOWN,
    }
}

/// Decode a key produced by [`encode_key`]. Unknown tags yield [`Key::Unknown`].
pub const fn decode_key(code: u32) -> Key {
    match code & 0xff {
        KEY_TAG_CHAR => match char::from_u32(code >> 8) {
            Some(c) => Key::Char(c),
            None => Key::Unknown,
        },
        KEY_TAG_ENTER => Key::Enter,
        KEY_TAG_BACKSPACE => Key::Backspace,
        KEY_TAG_TAB => Key::Tab,
        KEY_TAG_ESCAPE => Key::Escape,
        KEY_TAG_UP => Key::Up,
        KEY_TAG_DOWN => Key::Down,
        KEY_TAG_LEFT => Key::Left,
        KEY_TAG_RIGHT => Key::Right,
        KEY_TAG_HOME => Key::Home,
        KEY_TAG_END => Key::End,
        KEY_TAG_DELETE => Key::Delete,
        KEY_TAG_INTERRUPT => Key::Interrupt,
        KEY_TAG_CTRL_L => Key::CtrlL,
        KEY_TAG_CTRL_D => Key::CtrlD,
        KEY_TAG_PAGE_UP => Key::PageUp,
        KEY_TAG_PAGE_DOWN => Key::PageDown,
        _ => Key::Unknown,
    }
}

/// Return value of [`AppVTable::key`], matching `rkos_de::KeyOutcome`.
pub const KEY_OUTCOME_HANDLED: u32 = 0;
pub const KEY_OUTCOME_IGNORED: u32 = 1;
pub const KEY_OUTCOME_CLOSE: u32 = 2;

/// Function table exported by an app binary.
///
/// All functions receive the opaque app instance pointer returned by
/// `rkos_app_exports`. Calls happen on the kernel's thread of execution, one at
/// a time; the app does not need any locking.
#[repr(C)]
pub struct AppVTable {
    /// Window title as a borrowed string.
    pub title: extern "C" fn(*mut ()) -> StrRef,
    /// Preferred client size in pixels.
    pub preferred_size: extern "C" fn(*mut ()) -> Size,
    /// Paint the client area. `rect` is the absolute client rectangle; the
    /// framebuffer origin is the window content origin.
    pub draw: extern "C" fn(*mut (), *mut Framebuffer, Rect, *const Palette),
    /// Handle one key; returns one of the `KEY_OUTCOME_*` constants.
    pub key: extern "C" fn(*mut (), u32) -> u32,
    /// The window was resized.
    pub resize: extern "C" fn(*mut (), i32, i32),
    /// The kernel is done with the app; free all resources.
    pub destroy: extern "C" fn(*mut ()),
}

/// ABI v2 vtable extension.
///
/// The exported [`AppExports::vtable`] pointer of a v2 app points at this
/// struct; its first field is the complete v1 [`AppVTable`], so a v1 loader can
/// still read the base (but rkos checks the version and only casts to this type
/// when the app reported [`ABI_VERSION`]). v1 binaries never provide it.
#[repr(C)]
pub struct AppVTableV2 {
    /// The unchanged v1 function table.
    pub base: AppVTable,
    /// Return non-zero when the app needs continuous redraws (animation).
    pub wants_animation: extern "C" fn(*mut ()) -> u32,
    /// Hand binary data (e.g. a ROM from the initramfs) to the app.
    ///
    /// The bytes are only valid for the duration of the call; the app copies
    /// what it needs. `ptr` may be null when `len` is zero.
    pub set_data: extern "C" fn(*mut (), *const u8, usize),
}

// SAFETY: immutable static data in the app image, like `AppVTable`.
unsafe impl Sync for AppVTableV2 {}

// The vtable lives in the app's read-only data and never changes, so sharing
// the pointer between the loader and the app is sound.
unsafe impl Sync for AppVTable {}

/// Single symbol exported by every app binary.
#[repr(C)]
pub struct AppExports {
    /// Must equal [`ABI_VERSION`].
    pub abi_version: u32,
    /// The app's function table.
    pub vtable: *const AppVTable,
}

// SAFETY: both the exports record and the vtable are immutable statics in the
// loaded image; the loader only ever reads them.
unsafe impl Sync for AppExports {}

/// Optional bump allocator for freestanding app binaries.
///
/// Enable the `bump-alloc` feature and declare
///
/// ```ignore
/// #[global_allocator]
/// static ALLOC: rkos_app_abi::bump::BumpAlloc = rkos_app_abi::bump::BumpAlloc::new();
/// ```
///
/// The arena is a `.bss` static and therefore part of the app's `PT_LOAD`
/// memory size; the kernel zeroes it on load. Freeing is a no-op, which is
/// fine for short-lived desktop app instances.
#[cfg(feature = "bump-alloc")]
pub mod bump {
    use core::alloc::{GlobalAlloc, Layout};
    use core::sync::atomic::{AtomicUsize, Ordering};

    /// Size of the per-app allocation arena in bytes.
    ///
    /// The three app images are linked at 1 MiB steps
    /// (`0x5000_0000`, `0x5010_0000`, `0x5020_0000`), so each image (code plus
    /// BSS) must stay below the next base. 768 KiB leaves room for the code
    /// and all shell/grid allocations. Each app window is 1 MiB, so the
    /// arena plus code must stay below that.
    pub const HEAP_SIZE: usize = 768 * 1024;

    #[repr(C, align(16))]
    struct Arena([u8; HEAP_SIZE]);

    static mut ARENA: Arena = Arena([0; HEAP_SIZE]);
    static OFFSET: AtomicUsize = AtomicUsize::new(0);

    /// Never-freeing bump allocator backed by a static arena.
    pub struct BumpAlloc;

    impl BumpAlloc {
        pub const fn new() -> Self {
            Self
        }

        /// Bytes handed out so far.
        pub fn used() -> usize {
            OFFSET.load(Ordering::Relaxed)
        }
    }

    impl Default for BumpAlloc {
        fn default() -> Self {
            Self::new()
        }
    }

    unsafe impl GlobalAlloc for BumpAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the arena is a static; only this allocator touches it.
            let base = core::ptr::addr_of_mut!(ARENA) as *mut u8 as usize;
            let align = layout.align().max(1);
            let size = layout.size().max(1);
            let mut offset = OFFSET.load(Ordering::Relaxed);
            loop {
                let aligned = (base + offset + align - 1) & !(align - 1);
                let end = match aligned.checked_add(size) {
                    Some(end) => end,
                    None => return core::ptr::null_mut(),
                };
                if end > base + HEAP_SIZE {
                    return core::ptr::null_mut();
                }
                match OFFSET.compare_exchange_weak(
                    offset,
                    end - base,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return aligned as *mut u8,
                    Err(actual) => offset = actual,
                }
            }
        }

        unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {
            // Bump allocator: memory is reclaimed when the image is replaced.
        }
    }

    /// Stable allocation-error hook: halt instead of unwinding.
    #[no_mangle]
    pub extern "C" fn __rust_alloc_error_handler(_size: usize, _align: usize) -> ! {
        loop {
            core::hint::spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_version_is_stable() {
        assert_eq!(ABI_VERSION, 2);
        assert_eq!(ABI_VERSION_V1, 1);
        assert_eq!(APP_VERSION, "0.2.0 (kernel)");
    }

    #[test]
    fn key_roundtrip_covers_every_variant() {
        let keys = [
            Key::Char('A'),
            Key::Char('z'),
            Key::Char('0'),
            Key::Char(' '),
            Key::Enter,
            Key::Backspace,
            Key::Tab,
            Key::Escape,
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
            Key::Delete,
            Key::Interrupt,
            Key::CtrlL,
            Key::CtrlD,
            Key::PageUp,
            Key::PageDown,
            Key::Unknown,
        ];
        for key in keys {
            assert_eq!(decode_key(encode_key(key)), key, "roundtrip for {key:?}");
        }
    }

    #[test]
    fn char_does_not_collide_with_control_tags() {
        assert_eq!(encode_key(Key::Char('A')) & 0xff, 0);
        assert_eq!(encode_key(Key::Enter), 1);
        assert_eq!(encode_key(Key::Char('A')), (b'A' as u32) << 8);
        assert_eq!(decode_key(0xdead_beef), Key::Unknown);
    }

    #[test]
    fn structs_have_the_expected_c_layout() {
        assert_eq!(core::mem::size_of::<Size>(), 8);
        assert_eq!(core::mem::size_of::<Rect>(), 16);
        assert_eq!(core::mem::size_of::<Rgba>(), 4);
        assert_eq!(core::mem::size_of::<Palette>(), 11 * 4);
        assert_eq!(
            core::mem::size_of::<StrRef>(),
            2 * core::mem::size_of::<usize>()
        );
        assert_eq!(
            core::mem::align_of::<AppExports>(),
            core::mem::align_of::<usize>()
        );
        assert_eq!(
            core::mem::size_of::<AppVTable>(),
            6 * core::mem::size_of::<usize>()
        );
        assert_eq!(
            core::mem::size_of::<AppVTableV2>(),
            8 * core::mem::size_of::<usize>()
        );
        assert_eq!(core::mem::offset_of!(AppExports, abi_version), 0);
        assert_eq!(
            core::mem::offset_of!(AppExports, vtable),
            core::mem::size_of::<usize>()
        );
    }

    #[test]
    fn str_ref_borrows_static_utf8() {
        let s = StrRef::from_static("terminal");
        assert_eq!(s.len(), 8);
        assert!(!s.is_empty());
        // SAFETY: the pointer refers to a `'static` string literal.
        assert_eq!(unsafe { s.as_str() }, Some("terminal"));
        assert_eq!(StrRef::EMPTY.len(), 0);
    }
}
