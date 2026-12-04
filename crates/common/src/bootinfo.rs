//! Boot information passed from the UEFI bootloader to the kernel.

pub const MAGIC: u64 = 0x524B_4F53_4249_4E46; // "RKOSBINF"
/// Version of the `BootInfo` layout. Bump on any ABI change.
///
/// * v1: original handoff (kernel, memory map, framebuffer, cmdline).
/// * v2: appended the ustar initramfs address/size (obsolete).
/// * v3: replaces it with the RKPK system package (`package_base`/`package_size`).
///   v1 and v2 are deliberately rejected: booting them against a v3 kernel
///   would silently start without a system package.
pub const VERSION: u16 = 3;
/// Oldest `BootInfo` layout the kernel still accepts. v3 is the first layout
/// with the RKPK system package; older handoffs are rejected explicitly.
pub const MIN_VERSION: u16 = 3;
/// Maximum number of memory-map entries captured at handoff.
pub const MAX_MEMORY_ENTRIES: usize = 128;

/// Memory kinds, following the UEFI memory types that matter for the kernel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum MemoryKind {
    /// Usable RAM.
    Conventional = 0,
    /// Firmware loader code/data (reclaimable once boot services are gone).
    BootServices = 1,
    /// ACPI tables / reclaimable firmware data.
    Reclaimable = 2,
    /// Memory reserved by firmware or the platform.
    Reserved = 3,
    /// Memory holding our own kernel image / bootloader.
    Kernel = 4,
    /// MMIO / device memory.
    Device = 5,
    /// Bad memory.
    Bad = 6,
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct MemoryEntry {
    /// Physical base address.
    pub base: u64,
    /// Size in bytes.
    pub len: u64,
    /// Kind of region.
    pub kind: MemoryKind,
    /// 0 = memory map, 1 = MMIO.
    pub attributes: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct MemoryMap {
    pub entries: [MemoryEntry; MAX_MEMORY_ENTRIES],
    pub count: usize,
    /// Descriptor size used by the firmware (for documentation/debugging).
    pub descriptor_size: usize,
}

/// Framebuffer description (GOP), if available.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct FrameBuffer {
    pub base: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// `rkos_common::FbFormat` value: 0 = `Rgb32` (word `0x00RRGGBB`, memory
    /// B,G,R,X), 1 = `Bgr32` (word `0x00BBGGRR`, memory R,G,B,X). 2 = RGB565.
    pub pixel_format: u32,
}

/// The handoff structure. Must stay `repr(C)` and ABI-stable.
#[repr(C)]
pub struct BootInfo {
    pub magic: u64,
    pub version: u16,
    pub _reserved: u16,
    /// Physical load address of the kernel image.
    pub kernel_base: u64,
    /// Kernel image size in bytes.
    pub kernel_size: u64,
    /// Physical address of the ACPI RSDP / DTB, if provided (0 = none).
    pub fdt_base: u64,
    pub memory_map: MemoryMap,
    pub framebuffer: FrameBuffer,
    /// Kernel command line, NUL-terminated, fixed capacity.
    pub cmdline: [u8; 512],
    pub cmdline_len: usize,
    /// Physical address of the RKPK system package (v3+, 0 = none).
    pub package_base: u64,
    /// Size of the RKPK system package in bytes (v3+, 0 = none).
    pub package_size: u64,
}

impl BootInfo {
    pub const fn new() -> Self {
        Self {
            magic: MAGIC,
            version: VERSION,
            _reserved: 0,
            kernel_base: 0,
            kernel_size: 0,
            fdt_base: 0,
            memory_map: MemoryMap {
                entries: [MemoryEntry {
                    base: 0,
                    len: 0,
                    kind: MemoryKind::Reserved,
                    attributes: 0,
                }; MAX_MEMORY_ENTRIES],
                count: 0,
                descriptor_size: 0,
            },
            framebuffer: FrameBuffer {
                base: 0,
                size: 0,
                width: 0,
                height: 0,
                stride: 0,
                pixel_format: 0,
            },
            cmdline: [0; 512],
            cmdline_len: 0,
            package_base: 0,
            package_size: 0,
        }
    }

    /// Accept both the current and the previous layout version.
    pub fn is_valid(&self) -> bool {
        self.magic == MAGIC && (MIN_VERSION..=VERSION).contains(&self.version)
    }

    /// Whether this handoff carries an RKPK system package (valid for v3+).
    pub fn has_package(&self) -> bool {
        self.version >= 3 && self.package_base != 0 && self.package_size != 0
    }

    pub fn cmdline_str(&self) -> &str {
        let n = self.cmdline_len.min(self.cmdline.len());
        core::str::from_utf8(&self.cmdline[..n]).unwrap_or("")
    }
}

impl Default for BootInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// QEMU `virt` machine memory/device constants (used by the bootloader and kernel).
pub mod qemu_virt {
    /// Base of the PL011 UART.
    pub const UART0: usize = 0x0900_0000;
    /// GIC distributor base.
    pub const GICD: usize = 0x0800_0000;
    /// GIC CPU interface base.
    pub const GICC: usize = 0x0801_0000;
    /// RTC (PL031) base.
    pub const RTC: usize = 0x0901_0000;
    /// Debug exit device (QEMU semihosting/isa-debug-exit). Not used by default.
    pub const PSCI: usize = 0x0000_0000;
}
