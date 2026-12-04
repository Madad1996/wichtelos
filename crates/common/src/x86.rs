//! x86_64 handoff information (UEFI loader -> bare-metal kernel).
//!
//! This is deliberately a **separate** structure from the AArch64
//! [`crate::BootInfo`]: the two platforms have different firmware data
//! (ACPI RSDP vs. FDT/DTB) and the ARM layout is already ABI-frozen. Adding a
//! new `repr(C)` type keeps the ARM boot path untouched.
//!
//! ## Handoff convention (M1)
//!
//! After `ExitBootServices` the loader jumps to the kernel entry with:
//!
//! * `RDI` = physical address of [`X86BootInfo`] (identity mapped),
//! * `RSI` = 0,
//! * interrupts disabled (`cli`), paging left as the firmware set it up.
//!
//! The kernel copies/validates the structure before it installs its own page
//! tables. The field offsets below are part of the ABI; the size assertions at
//! the bottom of this file make an accidental change a compile error.

use crate::bootinfo::FrameBuffer;
use crate::bootinfo::{MemoryKind, MemoryMap};

/// `X86BootInfo` magic: ASCII "RKOSX64B" read as a little-endian `u64`.
pub const X86_MAGIC: u64 = 0x4236_3458_534F_4B52;
/// Layout version of [`X86BootInfo`]. Bump on any ABI change.
pub const X86_VERSION: u16 = 1;
/// `header_size` value for this layout (forward-compatible prefix length).
pub const X86_HEADER_SIZE: u32 = core::mem::size_of::<X86BootInfo>() as u32;
/// Maximum command-line length stored in the handoff.
pub const X86_CMDLINE_MAX: usize = 256;

/// Boot information passed from the x86_64 UEFI loader to the kernel.
///
/// All addresses are **physical** addresses; the kernel runs with an identity
/// mapping for the low 4 GiB plus an explicit mapping for the GOP framebuffer.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct X86BootInfo {
    /// [`X86_MAGIC`].
    pub magic: u64,
    /// [`X86_VERSION`].
    pub version: u16,
    /// Reserved, must be 0.
    pub _reserved: u16,
    /// Size of this structure as known to the loader.
    ///
    /// A future loader may append fields and keep the old prefix readable by
    /// checking this value against `size_of::<X86BootInfo>()`.
    pub header_size: u32,
    /// Physical load address of the kernel image (first `PT_LOAD` segment).
    pub kernel_base: u64,
    /// Size of the loaded kernel image in bytes (highest end - base).
    pub kernel_size: u64,
    /// Physical address of the ACPI RSDP (0 = not provided).
    pub rsdp: u64,
    /// GOP framebuffer description (linear, identity mapped by the kernel).
    pub framebuffer: FrameBuffer,
    /// Firmware memory map captured before `ExitBootServices`.
    pub memory_map: MemoryMap,
    /// Kernel command line, NUL-terminated, fixed capacity.
    pub cmdline: [u8; X86_CMDLINE_MAX],
    /// Number of valid bytes in `cmdline` (excluding the NUL).
    pub cmdline_len: u32,
    /// Native panel rotation in degrees clockwise (0/90/180/270).
    ///
    /// The loader sets 0 for M1. The kernel exports its own
    /// `PANEL_ROTATION_DEGREES` constant (90 for the Steam Deck) for the
    /// future DE/compositor; nothing rotates the framebuffer in M1 yet.
    pub panel_rotation: u32,
}

impl X86BootInfo {
    pub const fn new() -> Self {
        Self {
            magic: X86_MAGIC,
            version: X86_VERSION,
            _reserved: 0,
            header_size: X86_HEADER_SIZE,
            kernel_base: 0,
            kernel_size: 0,
            rsdp: 0,
            framebuffer: FrameBuffer {
                base: 0,
                size: 0,
                width: 0,
                height: 0,
                stride: 0,
                pixel_format: 0,
            },
            memory_map: MemoryMap {
                entries: [crate::bootinfo::MemoryEntry {
                    base: 0,
                    len: 0,
                    kind: MemoryKind::Reserved,
                    attributes: 0,
                }; crate::bootinfo::MAX_MEMORY_ENTRIES],
                count: 0,
                descriptor_size: 0,
            },
            cmdline: [0; X86_CMDLINE_MAX],
            cmdline_len: 0,
            panel_rotation: 0,
        }
    }

    /// Validate magic, version and the minimum header prefix.
    pub fn is_valid(&self) -> bool {
        self.magic == X86_MAGIC
            && self.version == X86_VERSION
            && self.header_size as usize >= core::mem::size_of::<X86BootInfo>()
    }

    /// Command line as `&str` (empty when absent or not UTF-8).
    pub fn cmdline_str(&self) -> &str {
        let n = (self.cmdline_len as usize).min(self.cmdline.len());
        core::str::from_utf8(&self.cmdline[..n]).unwrap_or("")
    }

    /// Sum of memory-map entries with `kind == Conventional` (in bytes).
    pub fn conventional_bytes(&self) -> u64 {
        let mut total = 0u64;
        for entry in self.memory_map.entries.iter().take(self.memory_map.count) {
            if entry.kind == MemoryKind::Conventional {
                total = total.saturating_add(entry.len);
            }
        }
        total
    }

    /// Sum of all memory-map entry lengths (in bytes).
    pub fn mapped_bytes(&self) -> u64 {
        let mut total = 0u64;
        for entry in self.memory_map.entries.iter().take(self.memory_map.count) {
            total = total.saturating_add(entry.len);
        }
        total
    }
}

impl Default for X86BootInfo {
    fn default() -> Self {
        Self::new()
    }
}

// ABI guards: these values are documented in `docs/X86_64.md`. Changing a
// field type/order changes the numbers and fails the build on purpose.
const _: () = assert!(core::mem::size_of::<FrameBuffer>() == 32);
const _: () = assert!(core::mem::size_of::<MemoryMap>() == 3088);
const _: () = assert!(core::mem::size_of::<X86BootInfo>() == 3424);
