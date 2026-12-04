//! Stable ABI between the rkos kernel and loadable `*.ko` modules.
//!
//! Modules are relocatable AArch64 ELF objects (`ET_REL`) loaded by
//! `rkos-module-loader`. They export a [`ModuleHeader`] under the symbol
//! [`MODULE_HEADER_SYMBOL`], receive exactly the [`KernelApi`] table and may
//! register a filesystem through `register_fs`.
//!
//! The table is append-only: new optional function groups are added as a
//! pointer at the end (like [`KernelApi::block`]) without changing the layout
//! of the fields before them. `abi_version` is bumped only for incompatible
//! changes.
#![no_std]

/// `"RKM1"` little endian.
pub const MAGIC: u32 = u32::from_le_bytes(*b"RKM1");
/// Current module ABI version.
pub const ABI_VERSION: u32 = 1;
/// Symbol a module exports with its [`ModuleHeader`].
pub const MODULE_HEADER_SYMBOL: &str = "rkos_module_header";

/// Entry points a module implements.
///
/// The header is `#[repr(C)]` and lives in the loaded module image; the loader
/// validates `magic`/`abi_version` before calling `init`.
#[repr(C)]
pub struct ModuleHeader {
    /// Must be [`MAGIC`].
    pub magic: u32,
    /// Must be [`ABI_VERSION`].
    pub abi_version: u32,
    /// NUL-terminated module name (e.g. `b"fat32\0"`).
    pub name: *const u8,
    /// Called with the kernel API after relocation.
    pub init: extern "C" fn(*const KernelApi) -> i32,
    /// Optional cleanup hook; may be a function that only returns.
    pub exit: extern "C" fn(),
}

/// File type for [`FsStat`].
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsFileType {
    File = 0,
    Directory = 1,
    CharDevice = 2,
    BlockDevice = 3,
}

/// Metadata returned by [`FsOps::stat`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FsStat {
    pub file_type: u32,
    pub mode: u32,
    pub size: u64,
    pub inode: u64,
    pub mtime_ms: u64,
}

/// Filesystem operations implemented by a module (e.g. `fat32.ko`).
///
/// All functions return `>= 0` on success or a negative errno (`-2` = ENOENT,
/// `-5` = EIO, `-22` = EINVAL, ...). Paths are NUL-terminated UTF-8 absolute
/// paths inside the mounted namespace. `readdir` writes packed
/// `[u8 kind][u32 name_len][name bytes]` entries and returns the used length.
#[repr(C)]
pub struct FsOps {
    /// NUL-terminated filesystem name (`b"fat32\0"`).
    pub name: *const u8,
    pub open: extern "C" fn(path: *const u8, flags: u32, mode: u32) -> i32,
    pub close: extern "C" fn(handle: i32) -> i32,
    pub read: extern "C" fn(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize,
    pub write: extern "C" fn(handle: i32, offset: u64, buf: *const u8, len: usize) -> isize,
    pub readdir: extern "C" fn(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize,
    pub stat: extern "C" fn(path: *const u8, out: *mut FsStat) -> i32,
    pub mkdir: extern "C" fn(path: *const u8, mode: u32) -> i32,
    pub unlink: extern "C" fn(path: *const u8) -> i32,
    pub rename: extern "C" fn(from: *const u8, to: *const u8) -> i32,
    pub fsync: extern "C" fn(handle: i32) -> i32,
}

/// Block-device access for modules. The kernel owns the device and exposes a
/// handle; a filesystem module opens e.g. `b"disk0\0"` and uses the handle for
/// all sector I/O.
///
/// Sectors are 512 bytes. `read`/`write` return `0` on success or a negative
/// errno; `sectors` returns the device size in 512-byte sectors.
#[repr(C)]
pub struct BlockApi {
    /// Open a block device by NUL-terminated name, returning `handle >= 0`.
    pub open: extern "C" fn(name: *const u8) -> i32,
    /// Close a handle.
    pub close: extern "C" fn(handle: i32) -> i32,
    /// Read `count` sectors starting at `lba` into `buf`.
    pub read: extern "C" fn(handle: i32, lba: u64, buf: *mut u8, count: u32) -> i32,
    /// Write `count` sectors starting at `lba` from `buf`.
    pub write: extern "C" fn(handle: i32, lba: u64, buf: *const u8, count: u32) -> i32,
    /// Flush a device's write cache.
    pub flush: extern "C" fn(handle: i32) -> i32,
    /// Device size in 512-byte sectors, or 0 for an invalid handle.
    pub sectors: extern "C" fn(handle: i32) -> u64,
}

/// The only kernel interface visible to modules.
#[repr(C)]
pub struct KernelApi {
    /// Log one NUL-terminated line (best effort, no allocation).
    pub log: extern "C" fn(*const u8),
    /// Register a filesystem under `name` (e.g. `"fat32"`). `ops` must stay
    /// valid for the lifetime of the module.
    pub register_fs: extern "C" fn(*const u8, *const FsOps) -> i32,
    /// Unregister a previously registered filesystem.
    pub unregister_fs: extern "C" fn(*const u8) -> i32,
    /// Allocate `size` bytes with `align`; returns null on failure.
    pub alloc: extern "C" fn(usize, usize) -> *mut u8,
    /// Free a pointer returned by [`KernelApi::alloc`].
    pub free: extern "C" fn(*mut u8, usize),
    /// Map a physical MMIO range and return its identity virtual address.
    pub mmio_map: extern "C" fn(u64, usize) -> *mut u8,
    /// Monotonic uptime in milliseconds.
    pub now_ms: extern "C" fn() -> u64,
    /// Append-only extension: block-device access (null in old kernels).
    pub block: *const BlockApi,
}

const _: () = {
    // The module header must stay exactly as documented for `RKM1`.
    assert!(core::mem::size_of::<ModuleHeader>() == 32);
    assert!(core::mem::size_of::<FsStat>() == 32);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_is_rkm1() {
        assert_eq!(MAGIC, u32::from_le_bytes(*b"RKM1"));
        assert_eq!(&MAGIC.to_le_bytes(), b"RKM1");
    }

    #[test]
    fn abi_is_one() {
        assert_eq!(ABI_VERSION, 1);
    }

    #[test]
    fn header_layout_is_c_compatible() {
        assert_eq!(core::mem::size_of::<ModuleHeader>(), 32);
        assert_eq!(core::mem::align_of::<ModuleHeader>(), 8);
    }

    extern "C" fn log(_: *const u8) {}
    extern "C" fn register_fs(_: *const u8, _: *const FsOps) -> i32 { 0 }
    extern "C" fn unregister_fs(_: *const u8) -> i32 { 0 }
    extern "C" fn alloc(_: usize, _: usize) -> *mut u8 { core::ptr::null_mut() }
    extern "C" fn free(_: *mut u8, _: usize) {}
    extern "C" fn mmio_map(_: u64, _: usize) -> *mut u8 { core::ptr::null_mut() }
    extern "C" fn now_ms() -> u64 { 0 }

    #[test]
    fn block_api_is_append_only_extension() {
        let _ = KernelApi {
            log,
            register_fs,
            unregister_fs,
            alloc,
            free,
            mmio_map,
            now_ms,
            block: core::ptr::null(),
        };
    }
}
