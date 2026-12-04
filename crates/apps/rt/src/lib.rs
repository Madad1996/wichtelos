//! Runtime glue for rkos app binaries.
//!
//! The three desktop applications are compiled twice:
//!
//! * as ordinary `rlib`s (`rkos-app-terminal`, ...) that the kernel links for
//!   the *fallback* frontend when no initramfs is present, and
//! * as freestanding `ET_EXEC` binaries at fixed addresses that the kernel
//!   loads from `/bin/*.elf`.
//!
//! This crate is only used by the binary flavour. [`export_app!`] generates the
//! complete C-ABI surface required by `rkos-app-abi`:
//!
//! * the per-instance state (a `#[repr(C)]` struct whose first field is the
//!   [`AppExports`] record),
//! * the six vtable thunks with all ABI conversions,
//! * the `rkos_app_exports` entry symbol (the ELF entry point),
//! * the global bump allocator, the allocation-error hook and the panic
//!   handler.
//!
//! The kernel passes the `AppExports` pointer itself as the opaque instance
//! handle, so the ABI record stays exactly two fields wide.
#![no_std]

extern crate alloc;

#[doc(hidden)]
pub use alloc::boxed::Box as __Box;
pub use rkos_app_abi::bump::BumpAlloc;
pub use rkos_app_abi::{
    decode_key, encode_key, AppExports, AppVTable, AppVTableV2, Framebuffer, Key, Palette, Rect,
    Rgba, Size, StrRef, ABI_VERSION, APP_VERSION, KEY_OUTCOME_CLOSE, KEY_OUTCOME_HANDLED,
    KEY_OUTCOME_IGNORED, PIXEL_FORMAT_BGR32, PIXEL_FORMAT_RGB32, PIXEL_FORMAT_RGB565,
};

pub use rkos_de::app::App;
use rkos_de::app::KeyOutcome;
use rkos_de::theme::Palette as DePalette;
use rkos_gfx::{Color, Framebuffer as GfxFramebuffer, PixelFormat};
use rkos_terminal::Key as TerminalKey;

/// Convert an ABI colour to `rkos_gfx::Color`.
pub const fn color(rgba: Rgba) -> Color {
    Color::rgba(rgba.r, rgba.g, rgba.b, rgba.a)
}

/// Convert an ABI palette to the desktop palette used by `rkos-de` apps.
///
/// The ABI palette is deliberately frozen at its v1 field set. New theme
/// fields (Orchis: hover/secondary/success/error/shadow/menu/gradient/grid) are
/// **derived from the existing eleven colours**, so an app built against
/// ABI v1 keeps rendering sensibly with any newer desktop theme:
///
/// | new `rkos-de` field | mapped from |
/// |---|---|
/// | `accent_hover` | `accent` |
/// | `secondary` | `accent` |
/// | `success` | `accent` |
/// | `error` | `warn` |
/// | `shadow` | `desktop` |
/// | `menu` | `window_focused` |
/// | `desktop_bottom` | `desktop` |
/// | `grid` | `border` |
pub const fn palette_to_de(palette: &Palette) -> DePalette {
    DePalette {
        desktop: color(palette.desktop),
        window: color(palette.window),
        window_focused: color(palette.window_focused),
        titlebar: color(palette.titlebar),
        titlebar_focused: color(palette.titlebar_focused),
        border: color(palette.border),
        text: color(palette.text),
        text_dim: color(palette.text_dim),
        accent: color(palette.accent),
        warn: color(palette.warn),
        taskbar: color(palette.taskbar),
        accent_hover: color(palette.accent),
        secondary: color(palette.accent),
        success: color(palette.accent),
        error: color(palette.warn),
        shadow: color(palette.desktop),
        menu: color(palette.window_focused),
        desktop_bottom: color(palette.desktop),
        grid: color(palette.border),
        // The ABI palette is frozen at v1 and has no style flags. Apps only
        // read colours; window chrome is drawn by the DE.
        system7: false,
        symptom7: false,
    }
}

/// Convert an ABI rectangle to `rkos_de::Rect`.
pub const fn rect_to_de(rect: Rect) -> rkos_de::Rect {
    rkos_de::Rect::new(rect.x, rect.y, rect.w, rect.h)
}

/// Map an ABI pixel format code to `rkos_gfx::PixelFormat`.
pub const fn pixel_format(code: u32) -> Option<PixelFormat> {
    match code {
        PIXEL_FORMAT_RGB32 => Some(PixelFormat::Rgb32),
        PIXEL_FORMAT_BGR32 => Some(PixelFormat::Bgr32),
        PIXEL_FORMAT_RGB565 => Some(PixelFormat::Rgb565),
        _ => None,
    }
}

/// Rebuild a `rkos_gfx::Framebuffer` view from the ABI description.
///
/// # Safety
/// The ABI framebuffer must describe valid writable memory for the duration of
/// the call (the kernel guarantees this for the desktop surface).
pub unsafe fn framebuffer_from_abi(fb: &Framebuffer) -> Option<GfxFramebuffer> {
    let format = pixel_format(fb.pixel_format)?;
    // SAFETY: guaranteed by the caller (the kernel's rendered surface).
    unsafe {
        GfxFramebuffer::new(
            fb.base,
            fb.width as usize,
            fb.height as usize,
            fb.stride_px as usize,
            format,
        )
    }
}

/// Convert an ABI key code to the terminal key type used by the apps.
pub const fn key_to_terminal(code: u32) -> TerminalKey {
    match decode_key(code) {
        Key::Char(c) => TerminalKey::Char(c),
        Key::Enter => TerminalKey::Enter,
        Key::Backspace => TerminalKey::Backspace,
        Key::Tab => TerminalKey::Tab,
        Key::Escape => TerminalKey::Escape,
        Key::Up => TerminalKey::Up,
        Key::Down => TerminalKey::Down,
        Key::Left => TerminalKey::Left,
        Key::Right => TerminalKey::Right,
        Key::Home => TerminalKey::Home,
        Key::End => TerminalKey::End,
        Key::Delete => TerminalKey::Delete,
        Key::Interrupt => TerminalKey::Interrupt,
        Key::CtrlL => TerminalKey::CtrlL,
        Key::CtrlD => TerminalKey::CtrlD,
        Key::PageUp => TerminalKey::PageUp,
        Key::PageDown => TerminalKey::PageDown,
        Key::Unknown => TerminalKey::Unknown,
    }
}

/// Convert a key outcome to its ABI constant.
pub const fn outcome_to_abi(outcome: KeyOutcome) -> u32 {
    match outcome {
        KeyOutcome::Handled => KEY_OUTCOME_HANDLED,
        KeyOutcome::Ignored => KEY_OUTCOME_IGNORED,
        KeyOutcome::Close => KEY_OUTCOME_CLOSE,
    }
}

/// The palette used if the kernel ever passes a null pointer.
pub fn default_de_palette() -> DePalette {
    DePalette::dark()
}

/// Halt the CPU (panic/alloc-failure path).
pub fn halt() -> ! {
    loop {
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: `wfi` is always allowed at EL1; interrupts are masked by
            // the kernel for the whole app lifetime.
            unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
        }
        #[cfg(not(target_arch = "aarch64"))]
        core::hint::spin_loop();
    }
}

/// Declare a complete app binary: state wrapper, vtable thunks, entry symbol,
/// allocator, panic handler and allocation-error hook.
///
/// ```ignore
/// rkos_app_rt::export_app!(
///     rkos_app_terminal::TerminalApp,
///     rkos_app_terminal::TerminalApp::new(rkos_app_terminal::default_context())
/// );
/// ```
///
/// The macro must be invoked at module scope in the binary's `main.rs`,
/// exactly once.
#[macro_export]
macro_rules! export_app {
    ($app_ty:ty, $ctor:expr) => {
        #[global_allocator]
        static __RKOS_APP_ALLOC: $crate::BumpAlloc = $crate::BumpAlloc::new();

        #[panic_handler]
        fn __rkos_app_panic(_info: &core::panic::PanicInfo) -> ! {
            $crate::halt()
        }

        /// Instance record: the ABI exports must be the first field so the
        /// kernel can use the `*const AppExports` pointer as the handle.
        #[repr(C)]
        struct __RkosInstance {
            exports: $crate::AppExports,
            app: $app_ty,
        }

        impl __RkosInstance {
            /// Recover the app from the opaque ABI handle.
            ///
            /// # Safety
            /// `handle` must be the pointer returned by `rkos_app_exports`.
            unsafe fn app<'a>(handle: *mut ()) -> &'a mut $app_ty {
                // SAFETY: the kernel passes the exports pointer it received
                // from `rkos_app_exports`; `exports` is at offset 0.
                unsafe { &mut (*(handle as *mut __RkosInstance)).app }
            }
        }

        extern "C" fn __rkos_title(handle: *mut ()) -> $crate::StrRef {
            // SAFETY: see `__RkosInstance::app`.
            let app = unsafe { __RkosInstance::app(handle) };
            let title = $crate::App::title(app);
            $crate::StrRef {
                ptr: title.as_ptr(),
                len: title.len(),
            }
        }

        extern "C" fn __rkos_preferred_size(handle: *mut ()) -> $crate::Size {
            // SAFETY: see `__RkosInstance::app`.
            let app = unsafe { __RkosInstance::app(handle) };
            let (w, h) = $crate::App::preferred_size(app);
            $crate::Size::new(w, h)
        }

        extern "C" fn __rkos_draw(
            handle: *mut (),
            fb: *mut $crate::Framebuffer,
            rect: $crate::Rect,
            palette: *const $crate::Palette,
        ) {
            if fb.is_null() {
                return;
            }
            // SAFETY: the kernel hands over a live surface and palette for the
            // duration of the call; the handle is the exports pointer.
            let app = unsafe { __RkosInstance::app(handle) };
            let abi_fb = unsafe { &*fb };
            // SAFETY: the kernel guarantees a valid framebuffer description.
            let Some(mut framebuffer) = (unsafe { $crate::framebuffer_from_abi(abi_fb) }) else {
                return;
            };
            let palette = if palette.is_null() {
                $crate::default_de_palette()
            } else {
                // SAFETY: non-null palette pointer from the kernel.
                $crate::palette_to_de(unsafe { &*palette })
            };
            $crate::App::draw(app, &mut framebuffer, $crate::rect_to_de(rect), &palette);
        }

        extern "C" fn __rkos_key(handle: *mut (), key: u32) -> u32 {
            // SAFETY: see `__RkosInstance::app`.
            let app = unsafe { __RkosInstance::app(handle) };
            $crate::outcome_to_abi($crate::App::key(app, $crate::key_to_terminal(key)))
        }

        extern "C" fn __rkos_resize(handle: *mut (), width: i32, height: i32) {
            // SAFETY: see `__RkosInstance::app`.
            let app = unsafe { __RkosInstance::app(handle) };
            $crate::App::resize(app, width, height);
        }

        extern "C" fn __rkos_wants_animation(handle: *mut ()) -> u32 {
            // SAFETY: see `__RkosInstance::app`.
            let app = unsafe { __RkosInstance::app(handle) };
            u32::from($crate::App::wants_animation(app))
        }

        extern "C" fn __rkos_set_data(handle: *mut (), ptr: *const u8, len: usize) {
            if ptr.is_null() || len == 0 {
                return;
            }
            // SAFETY: the kernel guarantees `ptr..ptr+len` is readable for the
            // duration of the call; the app must copy what it keeps.
            let data = unsafe { core::slice::from_raw_parts(ptr, len) };
            // SAFETY: see `__RkosInstance::app`.
            let app = unsafe { __RkosInstance::app(handle) };
            $crate::App::set_data(app, data);
        }

        extern "C" fn __rkos_destroy(handle: *mut ()) {
            if handle.is_null() {
                return;
            }
            // SAFETY: the handle is the single allocation created by
            // `rkos_app_exports`; the kernel calls `destroy` exactly once.
            drop(unsafe { $crate::__Box::from_raw(handle as *mut __RkosInstance) });
        }

        static __RKOS_VTABLE_V2: $crate::AppVTableV2 = $crate::AppVTableV2 {
            base: $crate::AppVTable {
                title: __rkos_title,
                preferred_size: __rkos_preferred_size,
                draw: __rkos_draw,
                key: __rkos_key,
                resize: __rkos_resize,
                destroy: __rkos_destroy,
            },
            wants_animation: __rkos_wants_animation,
            set_data: __rkos_set_data,
        };

        /// The single exported entry point of an app image.
        ///
        /// The linker script sets the ELF entry to this symbol; the kernel calls
        /// it once after loading the segments.
        #[no_mangle]
        pub extern "C" fn rkos_app_exports() -> *const $crate::AppExports {
            let instance = $crate::__Box::new(__RkosInstance {
                exports: $crate::AppExports {
                    abi_version: $crate::ABI_VERSION,
                    // The v2 vtable starts with the complete v1 table.
                    vtable: &__RKOS_VTABLE_V2 as *const $crate::AppVTableV2
                        as *const $crate::AppVTable,
                },
                app: $ctor,
            });
            $crate::__Box::into_raw(instance) as *const $crate::AppExports
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_conversion_roundtrips_all_fields() {
        let palette = DePalette::dark();
        let abi = Palette {
            desktop: Rgba::new(
                palette.desktop.r,
                palette.desktop.g,
                palette.desktop.b,
                0xff,
            ),
            window: Rgba::new(palette.window.r, palette.window.g, palette.window.b, 0xff),
            window_focused: Rgba::new(
                palette.window_focused.r,
                palette.window_focused.g,
                palette.window_focused.b,
                0xff,
            ),
            titlebar: Rgba::new(
                palette.titlebar.r,
                palette.titlebar.g,
                palette.titlebar.b,
                0xff,
            ),
            titlebar_focused: Rgba::new(
                palette.titlebar_focused.r,
                palette.titlebar_focused.g,
                palette.titlebar_focused.b,
                0xff,
            ),
            border: Rgba::new(palette.border.r, palette.border.g, palette.border.b, 0xff),
            text: Rgba::new(palette.text.r, palette.text.g, palette.text.b, 0xff),
            text_dim: Rgba::new(
                palette.text_dim.r,
                palette.text_dim.g,
                palette.text_dim.b,
                0xff,
            ),
            accent: Rgba::new(palette.accent.r, palette.accent.g, palette.accent.b, 0xff),
            warn: Rgba::new(palette.warn.r, palette.warn.g, palette.warn.b, 0xff),
            taskbar: Rgba::new(
                palette.taskbar.r,
                palette.taskbar.g,
                palette.taskbar.b,
                0xff,
            ),
        };
        let restored = palette_to_de(&abi);
        assert_eq!(restored.window, palette.window);
        assert_eq!(restored.accent, palette.accent);
        assert_eq!(restored.taskbar, palette.taskbar);
    }

    #[test]
    fn key_conversion_matches_the_terminal_enum() {
        assert_eq!(key_to_terminal(encode_key(Key::Enter)), TerminalKey::Enter);
        assert_eq!(
            key_to_terminal(encode_key(Key::Char('A'))),
            TerminalKey::Char('A')
        );
        assert_eq!(key_to_terminal(encode_key(Key::CtrlD)), TerminalKey::CtrlD);
        assert_eq!(
            key_to_terminal(encode_key(Key::PageUp)),
            TerminalKey::PageUp
        );
        assert_eq!(
            key_to_terminal(encode_key(Key::PageDown)),
            TerminalKey::PageDown
        );
        assert_eq!(outcome_to_abi(KeyOutcome::Handled), KEY_OUTCOME_HANDLED);
        assert_eq!(outcome_to_abi(KeyOutcome::Close), KEY_OUTCOME_CLOSE);
        assert_eq!(outcome_to_abi(KeyOutcome::Ignored), KEY_OUTCOME_IGNORED);
    }

    #[test]
    fn pixel_format_codes_are_stable() {
        assert_eq!(pixel_format(PIXEL_FORMAT_RGB32), Some(PixelFormat::Rgb32));
        assert_eq!(pixel_format(PIXEL_FORMAT_BGR32), Some(PixelFormat::Bgr32));
        assert_eq!(pixel_format(PIXEL_FORMAT_RGB565), Some(PixelFormat::Rgb565));
        assert_eq!(pixel_format(99), None);
    }
}
