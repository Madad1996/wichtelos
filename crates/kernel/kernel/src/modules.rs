//! Kernel-module handoff: load `/modules/*.ko`, call `init(&KernelApi)` and
//! expose the module filesystem to the VFS (FAT32 lives only in the module).
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_void};
use alloc::boxed::Box;
use rkos_common::BootInfo;
use rkos_drivers::virtio_blk::VirtioBlk;
use rkos_module_abi::{BlockApi, FsOps, KernelApi};
use rkos_vfs::Vfs;

use crate::{kprintln, timer};

struct State {
    block: Option<VirtioBlk>,
    fs: Option<(&'static str, &'static FsOps)>,
    module: Option<&'static rkos_module_loader::LoadedModule>,
}
struct StateCell(UnsafeCell<State>);
unsafe impl Sync for StateCell {}
static STATE: StateCell = StateCell(UnsafeCell::new(State {
    block: None,
    fs: None,
    module: None,
}));

fn state() -> &'static mut State {
    unsafe { &mut *STATE.0.get() }
}

fn c_str<'a>(ptr: *const c_char) -> &'a str {
    if ptr.is_null() { return ""; }
    let mut len = 0;
    unsafe { while *ptr.add(len) != 0 { len += 1; if len > 4096 { break; } } }
    unsafe { core::str::from_utf8(core::slice::from_raw_parts(ptr as *const u8, len)).unwrap_or("") }
}

extern "C" fn api_log(text: *const c_char) {
    rkos_log::logln!("module: {}", c_str(text));
}
extern "C" fn api_register_fs(name: *const c_char, ops: *const FsOps) -> i32 {
    if ops.is_null() { return -22; }
    let name = c_str(name);
    let name: &'static str = Box::leak(alloc::string::String::from(name).into_boxed_str());
    // SAFETY: the module image is leaked (`Box::leak`) and lives forever.
    let ops: &'static FsOps = unsafe { &*ops };
    state().fs = Some((name, ops));
    kprintln!("module: filesystem \"{}\" registriert", name);
    0
}
extern "C" fn api_unregister_fs(_name: *const c_char) -> i32 { 0 }
extern "C" fn api_alloc(size: usize, align: usize) -> *mut u8 {
    let Ok(layout) = core::alloc::Layout::from_size_align(size, align.max(16)) else { return core::ptr::null_mut() };
    unsafe { alloc::alloc::alloc(layout) }
}
extern "C" fn api_free(ptr: *mut u8, size: usize) {
    if ptr.is_null() || size == 0 { return; }
    if let Ok(layout) = core::alloc::Layout::from_size_align(size, 16) {
        unsafe { alloc::alloc::dealloc(ptr, layout) };
    }
}
extern "C" fn api_mmio_map(pa: u64, _len: usize) -> *mut u8 { pa as *mut u8 }
extern "C" fn api_now_ms() -> u64 { timer::now_ms() }

extern "C" fn block_open(_name: *const c_char) -> i32 {
    if state().block.is_some() { 0 } else { -19 }
}
extern "C" fn block_close(_handle: i32) -> i32 { 0 }
extern "C" fn block_read(handle: i32, lba: u64, buf: *mut u8, count: u32) -> i32 {
    if handle < 0 || buf.is_null() || count == 0 { return -22; }
    let Some(block) = state().block.as_mut() else { return -19; };
    let len = count as usize * 512;
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    match block.read_sector(lba, slice) { Ok(()) => 0, Err(_) => -5 }
}
extern "C" fn block_write(handle: i32, lba: u64, buf: *const u8, count: u32) -> i32 {
    if handle < 0 || buf.is_null() || count == 0 { return -22; }
    let Some(block) = state().block.as_mut() else { return -19; };
    let len = count as usize * 512;
    let slice = unsafe { core::slice::from_raw_parts(buf, len) };
    match block.write_sector(lba, slice) { Ok(()) => 0, Err(_) => -5 }
}
extern "C" fn block_flush(_handle: i32) -> i32 {
    let Some(block) = state().block.as_mut() else { return -19; };
    match block.flush() { Ok(()) => 0, Err(_) => -5 }
}
extern "C" fn block_sectors(handle: i32) -> u64 {
    if handle < 0 { return 0; }
    state().block.as_ref().map_or(0, |block| block.capacity_sectors())
}

static BLOCK_API: BlockApi = BlockApi {
    open: block_open,
    close: block_close,
    read: block_read,
    write: block_write,
    flush: block_flush,
    sectors: block_sectors,
};
struct ApiCell(UnsafeCell<KernelApi>);
unsafe impl Sync for ApiCell {}
static API: ApiCell = ApiCell(UnsafeCell::new(KernelApi {
    log: api_log,
    register_fs: api_register_fs,
    unregister_fs: api_unregister_fs,
    alloc: api_alloc,
    free: api_free,
    mmio_map: api_mmio_map,
    now_ms: api_now_ms,
    block: &BLOCK_API,
}));

/// Pick the writable data disk. The ESP is usually the first virtio-blk
/// device and is read-only; `VirtioBlk::init` skips already-bound transports.
fn init_block() {
    let mut block = VirtioBlk::init();
    if block.as_ref().is_some_and(|device| device.read_only()) {
        block = VirtioBlk::init();
    }
    if let Some(device) = block {
        kprintln!("block: virtio-blk 0 ({} Sektoren)", device.capacity_sectors());
        state().block = Some(device);
    } else {
        kprintln!("block: kein beschreibbares virtio-blk-Geraet");
    }
}

/// Load FAT32, initialise it and remember its registered FsOps.
pub fn init(boot: Option<&'static BootInfo>) {
    init_block();
    let Some(info) = boot else { kprintln!("module: kein Paket, fat32 nicht geladen"); return; };
    if !info.has_package() { kprintln!("module: kein Paket, fat32 nicht geladen"); return; }
    let size = info.package_size as usize;
    let Some(end) = info.package_base.checked_add(size as u64) else { return; };
    if size == 0 || end > crate::mmu::ram_end() { return; }
    let bytes = unsafe { core::slice::from_raw_parts(info.package_base as *const u8, size) };
    let Ok(package) = rkos_pkg::Pkg::open(bytes) else { kprintln!("module: Paket ungueltig"); return; };
    let Some(data) = package.lookup("/modules/fat32.ko") else {
        kprintln!("module: /modules/fat32.ko fehlt");
        return;
    };
    let resolver = |_name: &str| None;
    match rkos_module_loader::load(data, &resolver) {
        Ok(module) => {
            let module: &'static _ = Box::leak(Box::new(module));
            state().module = Some(module);
            let rc = module.init(unsafe { &*API.0.get() });
            if rc == 0 {
                kprintln!("module: fat32 init ok");
                kprintln!("module: fat32 geladen (ABI {}, {} Bytes)", rkos_module_abi::ABI_VERSION, data.len());
            } else {
                kprintln!("module: fat32 init failed ({})", rc);
            }
        }
        Err(error) => kprintln!("module: fat32 load failed: {:?}", error),
    }
}

/// Register the module filesystem and mount `/disk` after the VFS root exists.
pub fn mount_disk(vfs: &mut Vfs<'_>) {
    let Some((name, ops)) = state().fs else {
        kprintln!("module: keine FsOps registriert, /disk nicht gemountet");
        return;
    };
    if let Err(error) = vfs.register_fs(name, ops) {
        kprintln!("module: register_fs({}) failed: {:?}", name, error);
        return;
    }
    match vfs.mount_disk_module(name) {
        Ok(_) => kprintln!("vfs: /disk gemountet ({})", name),
        Err(error) => kprintln!("vfs: /disk mount failed: {:?}", error),
    }
}

// Keep the unused import warning-free for the C ABI pointer type.
const _: Option<*const c_void> = None;
