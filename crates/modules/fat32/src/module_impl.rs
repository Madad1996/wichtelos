//! FsOps + loadable-module glue for `fat32.ko`.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

use rkos_module_abi::{
    BlockApi, FsFileType, FsOps, FsStat, KernelApi, ModuleHeader, ABI_VERSION, MAGIC,
};

use crate::block::BlockDevice;
use crate::fat::FatFs;
use crate::support::{Errno, Fs, Inode};

const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_TRUNC: u32 = 0o1000;

const MAX_HANDLES: usize = 256;
const IO_CHUNK: usize = 512;

/// Global allocator backed by `KernelApi::alloc/free`.
struct ModuleAllocator;

static mut KERNEL_ALLOC: Option<KernelApiAlloc> = None;

#[derive(Clone, Copy)]
struct KernelApiAlloc {
    alloc: extern "C" fn(usize, usize) -> *mut u8,
    free: extern "C" fn(*mut u8, usize),
}

unsafe impl GlobalAlloc for ModuleAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the pointer is installed once in `module_init` before any
        // allocation happens (the init path itself only uses stack data until
        // then, apart from Vec/String writes *after* the store below).
        let Some(api) = (unsafe { ptr::read(ptr::addr_of!(KERNEL_ALLOC)) }) else {
            return ptr::null_mut();
        };
        (api.alloc)(layout.size().max(1), layout.align())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let Some(api) = (unsafe { ptr::read(ptr::addr_of!(KERNEL_ALLOC)) }) else {
            return;
        };
        (api.free)(ptr, layout.size().max(1));
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: ModuleAllocator = ModuleAllocator;

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

static mut API: *const KernelApi = ptr::null();
static mut BLOCK: *const BlockApi = ptr::null();
static mut BLOCK_HANDLE: i32 = -1;
static mut FS: Option<FatFs> = None;
static mut HANDLES: [Option<Inode>; MAX_HANDLES] = [None; MAX_HANDLES];

fn api() -> Option<&'static KernelApi> {
    // SAFETY: single-threaded module; written once by `module_init`.
    unsafe { (*ptr::addr_of!(API)).as_ref() }
}

fn fs() -> Option<&'static mut FatFs> {
    // SAFETY: single-threaded module; `FS` is only initialized/cleared by
    // `module_init`/`module_exit`.
    unsafe { (*ptr::addr_of_mut!(FS)).as_mut() }
}

fn log(message: &str) {
    let Some(api) = api() else {
        return;
    };
    let mut bytes = Vec::with_capacity(message.len() + 1);
    bytes.extend_from_slice(message.as_bytes());
    bytes.push(0);
    (api.log)(bytes.as_ptr());
}

fn fail(error: Errno) -> i32 {
    -error.code()
}

fn cpath(path: &str) -> Option<Vec<u8>> {
    if path.as_bytes().contains(&0) {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len() + 1);
    bytes.extend_from_slice(path.as_bytes());
    bytes.push(0);
    Some(bytes)
}

fn alloc_handle(ino: Inode) -> i32 {
    // SAFETY: single-threaded module.
    let handles = unsafe { &mut *ptr::addr_of_mut!(HANDLES) };
    for (index, slot) in handles.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(ino);
            return index as i32;
        }
    }
    fail(Errno::NFile)
}

fn handle_ino(handle: i32) -> Result<Inode, Errno> {
    if handle < 0 || handle as usize >= MAX_HANDLES {
        return Err(Errno::BadF);
    }
    // SAFETY: single-threaded module; index was bounds checked.
    let handles = unsafe { &*ptr::addr_of!(HANDLES) };
    handles[handle as usize].ok_or(Errno::BadF)
}

fn release_handle(handle: i32) -> Result<(), Errno> {
    if handle < 0 || handle as usize >= MAX_HANDLES {
        return Err(Errno::BadF);
    }
    // SAFETY: single-threaded module; index was bounds checked.
    let handles = unsafe { &mut *ptr::addr_of_mut!(HANDLES) };
    if handles[handle as usize].take().is_none() {
        log(&alloc::format!("fat32: close EBADF handle={}", handle));
        return Err(Errno::BadF);
    }
    Ok(())
}

fn fs_mut() -> Result<&'static mut FatFs, Errno> {
    fs().ok_or(Errno::NoDev)
}

unsafe fn out_slice<'a>(ptr: *mut u8, len: usize) -> Option<&'a mut [u8]> {
    if ptr.is_null() || len == 0 {
        return None;
    }
    // SAFETY: the caller (VFS framework) guarantees a writable buffer of
    // `len` bytes for the duration of the call.
    Some(unsafe { core::slice::from_raw_parts_mut(ptr, len) })
}

unsafe fn in_slice<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if ptr.is_null() && len != 0 {
        return None;
    }
    if len == 0 {
        return Some(&[]);
    }
    // SAFETY: the caller guarantees a readable buffer of `len` bytes.
    Some(unsafe { core::slice::from_raw_parts(ptr, len) })
}

extern "C" fn ffi_open(path: *const u8, flags: u32, mode: u32) -> i32 {
    if path.is_null() {
        return fail(Errno::Inval);
    }
    // SAFETY: FsOps contract: NUL-terminated path.
    let path = match unsafe { core::ffi::CStr::from_ptr(path as *const core::ffi::c_char) }
        .to_str()
    {
        Ok(path) => path,
        Err(_) => return fail(Errno::Inval),
    };
    let Ok(fs) = fs_mut() else {
        return fail(Errno::NoDev);
    };
    let ino = match fs.lookup(path) {
        Ok(ino) => {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return fail(Errno::Exists);
            }
            ino
        }
        Err(Errno::NoEnt) if flags & O_CREAT != 0 => match fs.create(path, mode) {
            Ok(ino) => ino,
            Err(error) => return fail(error),
        },
        Err(error) => return fail(error),
    };
    if flags & O_TRUNC != 0 {
        let access = flags & 3;
        if access != O_RDONLY {
            if let Err(error) = fs.truncate(ino, 0) {
                return fail(error);
            }
        }
    }
    alloc_handle(ino)
}

extern "C" fn ffi_close(handle: i32) -> i32 {
    match release_handle(handle) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}

extern "C" fn ffi_read(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize {
    let Ok(ino) = handle_ino(handle) else {
        let slot = if handle >= 0 && (handle as usize) < MAX_HANDLES {
            unsafe { (&*ptr::addr_of!(HANDLES))[handle as usize].is_some() }
        } else {
            false
        };
        log(&alloc::format!(
            "fat32: read EBADF handle={} slot={} offset={} len={}",
            handle,
            slot,
            offset,
            len
        ));
        return Errno::BadF.code() as isize * -1;
    };
    let Some(out) = (unsafe { out_slice(buf, len) }) else {
        return 0;
    };
    let Ok(fs) = fs_mut() else {
        return Errno::NoDev.code() as isize * -1;
    };
    match fs.read(ino, offset, out) {
        Ok(read) => read as isize,
        Err(error) => -(error.code() as isize),
    }
}

extern "C" fn ffi_write(handle: i32, offset: u64, buf: *const u8, len: usize) -> isize {
    let Ok(ino) = handle_ino(handle) else {
        return -(Errno::BadF.code() as isize);
    };
    let Some(data) = (unsafe { in_slice(buf, len) }) else {
        return -(Errno::Inval.code() as isize);
    };
    let Ok(fs) = fs_mut() else {
        return -(Errno::NoDev.code() as isize);
    };
    match fs.write(ino, offset, data) {
        Ok(written) => written as isize,
        Err(error) => -(error.code() as isize),
    }
}

extern "C" fn ffi_readdir(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize {
    let Ok(ino) = handle_ino(handle) else {
        return -(Errno::BadF.code() as isize);
    };
    let Some(out) = (unsafe { out_slice(buf, len) }) else {
        return 0;
    };
    let Ok(fs) = fs_mut() else {
        return -(Errno::NoDev.code() as isize);
    };
    let entries = match fs.entries(ino) {
        Ok(entries) => entries,
        Err(error) => return -(error.code() as isize),
    };
    let mut packed = Vec::new();
    for entry in entries {
        if entry.name.len() > u32::MAX as usize {
            continue;
        }
        packed.push(match entry.kind {
            crate::FileKind::Directory => FsFileType::Directory as u8,
            crate::FileKind::Regular => FsFileType::File as u8,
        });
        packed.extend_from_slice(&(entry.name.len() as u32).to_le_bytes());
        packed.extend_from_slice(entry.name.as_bytes());
    }
    let offset = match usize::try_from(offset) {
        Ok(offset) => offset,
        Err(_) => return 0,
    };
    if offset >= packed.len() {
        return 0;
    }
    let count = out.len().min(packed.len() - offset);
    out[..count].copy_from_slice(&packed[offset..offset + count]);
    count as isize
}

extern "C" fn ffi_stat(path: *const u8, out: *mut FsStat) -> i32 {
    if path.is_null() || out.is_null() {
        return fail(Errno::Inval);
    }
    let path = match unsafe { core::ffi::CStr::from_ptr(path as *const core::ffi::c_char) }
        .to_str()
    {
        Ok(path) => path,
        Err(_) => return fail(Errno::Inval),
    };
    let Ok(fs) = fs_mut() else {
        return fail(Errno::NoDev);
    };
    let ino = match fs.lookup(path) {
        Ok(ino) => ino,
        Err(error) => return fail(error),
    };
    let stat = match fs.stat(ino) {
        Ok(stat) => stat,
        Err(error) => return fail(error),
    };
    // SAFETY: FsOps contract: valid writable FsStat pointer.
    unsafe {
        *out = FsStat {
            file_type: if stat.is_dir {
                FsFileType::Directory as u32
            } else {
                FsFileType::File as u32
            },
            mode: stat.mode,
            size: stat.size,
            inode: stat.ino,
            mtime_ms: 0,
        };
    }
    0
}

extern "C" fn ffi_mkdir(path: *const u8, mode: u32) -> i32 {
    path_call(path, |fs, path| fs.mkdir(path, mode).map(|_| ()))
}

extern "C" fn ffi_unlink(path: *const u8) -> i32 {
    path_call(path, |fs, path| fs.unlink(path))
}

extern "C" fn ffi_rename(from: *const u8, to: *const u8) -> i32 {
    if from.is_null() || to.is_null() {
        return fail(Errno::Inval);
    }
    let from = match unsafe { core::ffi::CStr::from_ptr(from as *const core::ffi::c_char) }
        .to_str()
    {
        Ok(path) => path,
        Err(_) => return fail(Errno::Inval),
    };
    let to = match unsafe { core::ffi::CStr::from_ptr(to as *const core::ffi::c_char) }.to_str() {
        Ok(path) => path,
        Err(_) => return fail(Errno::Inval),
    };
    let Ok(fs) = fs_mut() else {
        return fail(Errno::NoDev);
    };
    match fs.rename(from, to) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}

extern "C" fn ffi_fsync(handle: i32) -> i32 {
    let Ok(ino) = handle_ino(handle) else {
        return fail(Errno::BadF);
    };
    let Ok(fs) = fs_mut() else {
        return fail(Errno::NoDev);
    };
    match fs.fsync(ino) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}

fn path_call(
    path: *const u8,
    f: impl FnOnce(&FatFs, &str) -> Result<(), Errno>,
) -> i32 {
    if path.is_null() {
        return fail(Errno::Inval);
    }
    let path = match unsafe { core::ffi::CStr::from_ptr(path as *const core::ffi::c_char) }
        .to_str()
    {
        Ok(path) => path,
        Err(_) => return fail(Errno::Inval),
    };
    let Ok(fs) = fs_mut() else {
        return fail(Errno::NoDev);
    };
    match f(fs, path) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}

/// Wrapper so the raw-pointer-bearing FsOps table can live in a `static`.
pub struct SyncFsOps(pub FsOps);

// SAFETY: the module is loaded once into a single-threaded kernel and the
// table is immutable after `module_init`.
unsafe impl Sync for SyncFsOps {}

/// FsOps table registered as `"fat32"`.
pub static FSOPS: SyncFsOps = SyncFsOps(FsOps {
    name: b"fat32\0".as_ptr(),
    open: ffi_open,
    close: ffi_close,
    read: ffi_read,
    write: ffi_write,
    readdir: ffi_readdir,
    stat: ffi_stat,
    mkdir: ffi_mkdir,
    unlink: ffi_unlink,
    rename: ffi_rename,
    fsync: ffi_fsync,
});

struct ModuleBlockDevice {
    api: &'static BlockApi,
    handle: i32,
}

fn block_error(code: i32) -> Errno {
    match -code {
        2 => Errno::NoEnt,
        5 => Errno::Io,
        9 => Errno::BadF,
        19 => Errno::NoDev,
        22 => Errno::Inval,
        30 => Errno::Rofs,
        _ => Errno::Io,
    }
}

impl BlockDevice for ModuleBlockDevice {
    fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Errno> {
        if buf.len() != 512 {
            return Err(Errno::Inval);
        }
        let result = (self.api.read)(self.handle, lba, buf.as_mut_ptr(), 1);
        if result < 0 {
            Err(block_error(result))
        } else {
            Ok(())
        }
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), Errno> {
        if buf.len() != 512 {
            return Err(Errno::Inval);
        }
        let result = (self.api.write)(self.handle, lba, buf.as_ptr(), 1);
        if result < 0 {
            Err(block_error(result))
        } else {
            Ok(())
        }
    }

    fn sector_count(&self) -> u64 {
        (self.api.sectors)(self.handle)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        let result = (self.api.flush)(self.handle);
        if result < 0 {
            Err(block_error(result))
        } else {
            Ok(())
        }
    }
}

fn cleanup() {
    // SAFETY: single-threaded module.
    unsafe {
        *ptr::addr_of_mut!(FS) = None;
        let handle = *ptr::addr_of!(BLOCK_HANDLE);
        let block = *ptr::addr_of!(BLOCK);
        if !block.is_null() && handle >= 0 {
            ((*block).close)(handle);
        }
        *ptr::addr_of_mut!(BLOCK_HANDLE) = -1;
        *ptr::addr_of_mut!(BLOCK) = ptr::null();
        *ptr::addr_of_mut!(API) = ptr::null();
        *ptr::addr_of_mut!(KERNEL_ALLOC) = None;
    }
}

/// Module entry point, called by the loader after relocation.
pub extern "C" fn module_init(api: *const KernelApi) -> i32 {
    if api.is_null() {
        return -19; // -ENODEV
    }
    // SAFETY: the loader passes a valid, module-lifetime KernelApi table.
    let kernel_api = unsafe { &*api };
    unsafe {
        *ptr::addr_of_mut!(API) = api;
        *ptr::addr_of_mut!(KERNEL_ALLOC) = Some(KernelApiAlloc {
            alloc: kernel_api.alloc,
            free: kernel_api.free,
        });
    }
    let block = kernel_api.block;
    if block.is_null() {
        log("fat32: kernel has no BlockApi");
        cleanup();
        return -19; // -ENODEV
    }
    // SAFETY: BlockApi is provided by the kernel for the module lifetime.
    let block = unsafe { &*block };
    let handle = (block.open)(b"disk0\0".as_ptr());
    if handle < 0 {
        log("fat32: cannot open disk0");
        cleanup();
        return handle;
    }
    unsafe {
        *ptr::addr_of_mut!(BLOCK) = block;
        *ptr::addr_of_mut!(BLOCK_HANDLE) = handle;
    }
    let device = ModuleBlockDevice { api: block, handle };
    match FatFs::new(Box::new(device)) {
        Ok(fs) => unsafe {
            *ptr::addr_of_mut!(FS) = Some(fs);
        },
        Err(error) => {
            log("fat32: invalid FAT32 image");
            cleanup();
            return -error.code();
        }
    }
    let result = (kernel_api.register_fs)(b"fat32\0".as_ptr(), &FSOPS.0);
    if result < 0 {
        log("fat32: register_fs failed");
        cleanup();
        return result;
    }
    log("fat32: registered (disk0)");
    0
}

/// Module cleanup hook.
pub extern "C" fn module_exit() {
    if let Some(api) = api() {
        let _ = (api.unregister_fs)(b"fat32 ".as_ptr());
    }
    cleanup();
}

/// Header exported under the `rkos_module_header` symbol.
#[no_mangle]
pub static mut rkos_module_header: ModuleHeader = ModuleHeader {
    magic: MAGIC,
    abi_version: ABI_VERSION,
    name: b"fat32\0".as_ptr(),
    init: module_init,
    exit: module_exit,
};
