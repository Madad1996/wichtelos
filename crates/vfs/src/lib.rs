//! rkos virtual filesystem: the single filesystem API for the kernel shell,
//! the desktop/apps and the Linux-ABI file layer.
//!
//! # Mount namespace
//!
//! [`Vfs::new`] creates the default namespace; the root is mounted later with
//! [`Vfs::mount_pkg`]:
//!
//! | Mount | Backing | Writable | Persistent |
//! |---|---|---|---|
//! | `/` | RKPK package lower + [`TmpFs`] upper via [`OverlayFs`] | yes (copy-up into RAM) | package |
//! | `/tmp`, `/run` | [`TmpFs`] | yes | no (RAM) |
//! | `/dev` | `DevFs` (`console`, `null`, `tty`, `fb0`, `input0`, `rtc`) | device semantics | — |
//! | `/disk` | FAT32 module (`fat32.ko`) via [`ModuleFs`] | yes | yes |
//!
//! Non-root mounts shadow the root tree. Mount points are materialised as
//! directories in the parent filesystem when that is writable, so `list("/")`
//! shows `tmp`, `run`, `dev` and `disk` even when the system package does not
//! contain them.
//!
//! # Overlay and persistence
//!
//! The root overlay keeps the system package read-only: reads come from the
//! upper layer when a path was modified and from the package otherwise. Writing
//! a lower file copies it up into the upper [`TmpFs`]; deleting one records a
//! whiteout. Files below `/tmp`, `/run` and the overlay upper layer live in
//! RAM only; `/disk` is FAT32 and survives a reboot once [`Vfs::fsync`] (or
//! unmount) flushed the sector cache.
//!
//! # Files and open flags
//!
//! [`Vfs::open`] supports `O_RDONLY`/`O_WRONLY`/`O_RDWR`, `O_CREAT`, `O_EXCL`,
//! `O_TRUNC`, `O_APPEND` and `O_DIRECTORY`. A write open on a read-only
//! filesystem (a raw package mount) fails with `EROFS`; the root overlay
//! accepts writes and copies up.
//!
//! For applications and the shell a path API is available without file
//! descriptors: [`Vfs::read_file`], [`Vfs::write_file`], [`Vfs::list`],
//! [`Vfs::rename`], [`Vfs::remove`], [`Vfs::mkdir`], [`Vfs::create`],
//! [`Vfs::fsync`].
//!
//! [`FileTableState`] implements [`rkos_linux_abi::traits::FileTable`]:
//! descriptors 0-2 are the console and everything else is backed by a file
//! description. `dup`/`dup2` share offset and directory cursor.
//!
//! The crate is `no_std` + `alloc`, has no hardware access and depends only on
//! `rkos-linux-abi`, `rkos-terminal`, `rkos-log`, `rkos-module-abi` and `rkos-pkg`.

#![cfg_attr(not(test), no_std)]
// The mount table shares filesystems through `Arc` for ownership only; the
// kernel is single-threaded, so `RefCell`-based filesystems are intentional.
#![allow(clippy::arc_with_non_send_sync)]

extern crate alloc;

pub mod adapters;
pub mod devices;
pub mod modulefs;
pub mod overlay;
pub mod path;
pub mod pkgfs;
pub mod ramfs;
pub mod tmpfs;
pub mod tty;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell, UnsafeCell};
use core::sync::atomic::{AtomicUsize, Ordering};

pub use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::ioctl::{
    self as abi_ioctl, RKIO_FB_FLUSH, RKIO_FB_INFO, RKIO_FB_MODE_GET, RKIO_FB_MODE_SET,
};
use rkos_linux_abi::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT};
pub use rkos_linux_abi::traits::{Console, File, FileStat, FileTable, NetSockets};
use rkos_linux_abi::MmapInfo;

pub use crate::adapters::TerminalFs;
pub use crate::devices::{
    shared_framebuffer, shared_input, shared_rtc, FramebufferDevice, FramebufferInfo, InputDevice,
    RtcDevice, RtcTime, SharedFramebuffer, SharedInput, SharedRtc, FRAMEBUFFER_INFO_SIZE,
    PIXEL_FORMAT_BGRX, PIXEL_FORMAT_RGB565, PIXEL_FORMAT_RGBX, RTC_TIME_SIZE,
};
pub use crate::modulefs::ModuleFs;
pub use crate::overlay::OverlayFs;
pub use crate::path::{join, normalize, MAX_PATH};
pub use crate::pkgfs::PkgFs;
pub use crate::ramfs::{
    DevId, DirEntry, FileKind, Fs, Inode, RamFs, DT_CHR, DT_DIR, DT_FIFO, DT_REG, DT_UNKNOWN,
    ROOT_INO, S_IFCHR, S_IFDIR, S_IFIFO, S_IFMT, S_IFREG, S_IFSOCK,
};
pub use crate::tmpfs::TmpFs;
pub use crate::tty::{
    shared_console, ConsoleDevice, SharedConsole, Termios, Tty, WinSize, B38400, CREAD, CS8, ECHO,
    ECHOE, ECHOK, ICANON, ICRNL, IEXTEN, ISIG, IXON, ONLCR, OPOST, TCGETS, TCSETS, TCSETSF,
    TCSETSW, TIOCGWINSZ, TIOCSWINSZ, VEOF, VERASE, VINTR, VKILL, VMIN, VQUIT, VTIME,
};
pub use rkos_terminal::io::{Key, TextIo};

/// `open` flag: read-only (zero).
pub const O_RDONLY: u32 = 0;
/// `open` flag: write-only.
pub const O_WRONLY: u32 = 1;
/// `open` flag: read/write.
pub const O_RDWR: u32 = 2;
/// Mask for the access mode bits.
pub const O_ACCMODE: u32 = 3;
pub const O_CREAT: u32 = 0o100;
pub const O_EXCL: u32 = 0o200;
pub const O_NOCTTY: u32 = 0o400;
pub const O_TRUNC: u32 = 0o1000;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;
pub const O_DIRECTORY: u32 = 0o200000;
pub const O_NOFOLLOW: u32 = 0o400000;
pub const O_CLOEXEC: u32 = 0o2000000;

/// `lseek` whence: absolute offset.
pub const SEEK_SET: u32 = 0;
/// `lseek` whence: relative to the current offset.
pub const SEEK_CUR: u32 = 1;
/// `lseek` whence: relative to the end of the file.
pub const SEEK_END: u32 = 2;

/// Highest file descriptor number the table accepts (`RLIMIT_NOFILE`-ish).
pub const MAX_FDS: i32 = 1024;

/// Identifier returned by [`Vfs::mount`]/[`Vfs::mount_module`].
pub type MountId = u64;

/// Defensive cap for [`Vfs::read_file`] allocations (64 MiB).
pub const MAX_READ_SIZE: usize = 64 * 1024 * 1024;

/// Capacity of a pipe created with [`rkos_linux_abi::FileTable::pipe`]
/// (64 KiB, like the default Linux pipe buffer).
pub const PIPE_CAPACITY: usize = 64 * 1024;

/// `/dev/kmsg` ioctl: drop all records and reset the sequence.
pub const RKIO_LOG_CLEAR: u64 = 0x524b_3001;
/// `/dev/kmsg` ioctl: append one UTF-8 text record.
pub const RKIO_LOG_WRITE: u64 = 0x524b_3002;
/// Maximum text accepted by [`RKIO_LOG_WRITE`].
pub const KMSG_WRITE_MAX: usize = 256;

/// Fixed backing capacity of one memfd (4 MiB, enough for 1024x768x4).
pub const MEMFD_CAPACITY: usize = 4 * 1024 * 1024;
/// Page size assumed for the memfd mmap window.
const PAGE_SIZE: usize = 4096;
/// Maximum queued messages per socket direction.
const SOCKET_QUEUE: usize = 64;

/// Dedicated shared-memory arena outside the kernel heap. memfd payloads are
/// carved from here, so several surfaces cannot exhaust the heap.
const SHM_ARENA_BYTES: usize = 12 * 1024 * 1024;

#[repr(align(4096))]
struct ShmStorage(UnsafeCell<[u8; SHM_ARENA_BYTES]>);
// SAFETY: the bump pointer is the only allocator state; `alloc_shm` uses a
// CAS and every returned range is disjoint, so immutable/mutable slices never
// alias for different memfds.
unsafe impl Sync for ShmStorage {}

static SHM_ARENA: ShmStorage = ShmStorage(UnsafeCell::new([0u8; SHM_ARENA_BYTES]));
static SHM_NEXT: AtomicUsize = AtomicUsize::new(0);

fn alloc_shm(size: usize) -> Option<u64> {
    let size = align_up(size, PAGE_SIZE);
    if size == 0 {
        return None;
    }
    let base = SHM_ARENA.0.get() as usize;
    let mut next = SHM_NEXT.load(Ordering::Relaxed);
    loop {
        let end = next.checked_add(size)?;
        if end > SHM_ARENA_BYTES {
            return None;
        }
        match SHM_NEXT.compare_exchange_weak(next, end, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return Some((base + next) as u64),
            Err(actual) => next = actual,
        }
    }
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Reset the memfd shared-memory arena to its initial state.
///
/// Only safe after **every** memfd descriptor is closed and every user mapping
/// of the arena was unmapped (a userland restart does both). Reusing the arena
/// keeps repeated restarts from exhausting the fixed 12 MiB budget.
pub fn reset_shm_arena() {
    SHM_NEXT.store(0, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Alternative file descriptions
// ---------------------------------------------------------------------------

/// An open file description.
///
/// The enum keeps the set of possible descriptions small and allows `dup` to
/// clone a description without `unsafe`: regular files and directories share
/// their offset through `Rc<Cell<_>>`, device files share the console handle.
pub struct OpenFile<'a> {
    inner: FileInner<'a>,
}

enum FileInner<'a> {
    File(FileDesc<'a>),
    Dir(DirFile<'a>),
    Null(NullFile),
    Console(ConsoleFile),
    Pipe(PipeFile),
    Framebuffer(FramebufferFile),
    Input(InputFile),
    Rtc(RtcFile),
    Kmsg(KmsgFile),
    Memfd(MemfdFile),
    Socket(SocketFile<'a>),
    /// AF_INET socket: descriptor state lives in the kernel's `NetSockets`
    /// backend; the VFS only carries the opaque handle.
    Net(NetFile),
}

struct NetFile {
    backend: &'static dyn NetSockets,
    id: u64,
}

#[derive(Clone)]
struct FileDesc<'a> {
    fs: Arc<dyn Fs + 'a>,
    ino: Inode,
    offset: Rc<Cell<u64>>,
    readable: bool,
    writable: bool,
    append: bool,
}

#[derive(Clone)]
struct DirFile<'a> {
    fs: Arc<dyn Fs + 'a>,
    ino: Inode,
    cursor: Rc<Cell<u64>>,
}

#[derive(Clone, Copy)]
struct NullFile;

#[derive(Clone)]
struct ConsoleFile {
    console: Option<SharedConsole>,
    readable: bool,
    writable: bool,
}

/// Shared state of a pipe; both ends hold an `Rc` to this buffer.
struct PipeBuffer {
    data: VecDeque<u8>,
    readers: usize,
    writers: usize,
}

/// One end of a pipe. Cloning (via `dup`) bumps the end counter so the other
/// side only sees EOF/`EPIPE` after the last descriptor closed.
struct PipeFile {
    buffer: Rc<RefCell<PipeBuffer>>,
    read_end: bool,
}

impl Clone for PipeFile {
    fn clone(&self) -> Self {
        if let Ok(mut state) = self.buffer.try_borrow_mut() {
            if self.read_end {
                state.readers += 1;
            } else {
                state.writers += 1;
            }
        }
        Self {
            buffer: self.buffer.clone(),
            read_end: self.read_end,
        }
    }
}

impl Drop for PipeFile {
    fn drop(&mut self) {
        // `try_borrow_mut` avoids a panic if a pipe end is ever dropped while
        // the buffer happens to be borrowed (it is never dropped from inside a
        // read/write call, so this is just defensive).
        if let Ok(mut state) = self.buffer.try_borrow_mut() {
            if self.read_end {
                state.readers = state.readers.saturating_sub(1);
            } else {
                state.writers = state.writers.saturating_sub(1);
            }
        }
    }
}

#[derive(Clone)]
struct FramebufferFile {
    device: SharedFramebuffer,
    offset: Rc<Cell<u64>>,
}

#[derive(Clone)]
struct InputFile {
    device: SharedInput,
}

#[derive(Clone)]
struct RtcFile {
    device: SharedRtc,
}

#[derive(Clone)]
struct KmsgFile {
    cursor: Rc<Cell<u32>>,
}

#[derive(Clone)]
struct MemfdFile {
    state: Rc<RefCell<MemfdState>>,
    offset: Rc<Cell<u64>>,
}

struct MemfdState {
    /// Physical base of the arena block, 0 until the first resize/write.
    base: u64,
    /// Page-rounded bytes owned in the arena.
    capacity: usize,
    /// Logical file length.
    len: usize,
}

impl MemfdState {
    fn new() -> Self {
        Self {
            base: 0,
            capacity: 0,
            len: 0,
        }
    }

    fn data(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: `base` points into the dedicated 32 MiB arena and `len`
        // never exceeds the allocated capacity; the arena is identity mapped.
        unsafe { core::slice::from_raw_parts(self.base as *const u8, self.len) }
    }

    fn data_mut(&mut self) -> &mut [u8] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: see `data`; `&mut self` guarantees exclusive access to this
        // memfd's range (different memfds get disjoint arena ranges).
        unsafe { core::slice::from_raw_parts_mut(self.base as *mut u8, self.len) }
    }

    fn resize(&mut self, len: usize) -> Result<(), Errno> {
        if len > MEMFD_CAPACITY {
            return Err(Errno::NoMem);
        }
        if len > self.capacity {
            let new_capacity = align_up(len, PAGE_SIZE);
            let new_base = alloc_shm(new_capacity).ok_or(Errno::NoMem)?;
            if self.len > 0 {
                // SAFETY: old and new ranges are disjoint arena blocks.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        self.base as *const u8,
                        new_base as *mut u8,
                        self.len,
                    );
                }
            }
            self.base = new_base;
            self.capacity = new_capacity;
        }
        if len > self.len {
            // New arena memory is zeroed on first use; clear any gap explicitly
            // for shrink-then-grow within the same block.
            let start = self.base as usize + self.len;
            let end = self.base as usize + len;
            // SAFETY: [start, end) is inside this memfd's arena capacity.
            unsafe {
                core::ptr::write_bytes(start as *mut u8, 0, end - start);
            }
        }
        self.len = len;
        Ok(())
    }

    fn mapped_len(&self) -> u64 {
        self.capacity as u64
    }
}

/// One end of an AF_UNIX `socketpair`.
struct SocketFile<'a> {
    state: Rc<RefCell<SocketState<'a>>>,
    end: usize,
}

struct SocketState<'a> {
    queues: [VecDeque<SocketMessage<'a>>; 2],
    /// Number of open descriptions per end.
    open: [usize; 2],
}

struct SocketMessage<'a> {
    data: Vec<u8>,
    fds: Vec<OpenFile<'a>>,
}

impl<'a> Clone for SocketFile<'a> {
    fn clone(&self) -> Self {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.open[self.end] += 1;
        }
        Self {
            state: self.state.clone(),
            end: self.end,
        }
    }
}

impl Drop for SocketFile<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.open[self.end] = state.open[self.end].saturating_sub(1);
        }
    }
}

impl<'a> SocketFile<'a> {
    fn peer_open(&self) -> bool {
        self.state.borrow().open[1 - self.end] > 0
    }

    fn readable(&self) -> bool {
        !self.state.borrow().queues[self.end].is_empty()
    }
}

impl<'a> OpenFile<'a> {
    fn console(console: Option<SharedConsole>, readable: bool, writable: bool) -> Self {
        Self {
            inner: FileInner::Console(ConsoleFile {
                console,
                readable,
                writable,
            }),
        }
    }

    fn file(
        fs: Arc<dyn Fs + 'a>,
        ino: Inode,
        readable: bool,
        writable: bool,
        append: bool,
    ) -> Self {
        Self {
            inner: FileInner::File(FileDesc {
                fs,
                ino,
                offset: Rc::new(Cell::new(0)),
                readable,
                writable,
                append,
            }),
        }
    }

    fn pipe(buffer: Rc<RefCell<PipeBuffer>>, read_end: bool) -> Self {
        Self {
            inner: FileInner::Pipe(PipeFile { buffer, read_end }),
        }
    }

    fn framebuffer(device: SharedFramebuffer) -> Self {
        Self {
            inner: FileInner::Framebuffer(FramebufferFile {
                device,
                offset: Rc::new(Cell::new(0)),
            }),
        }
    }

    fn input(device: SharedInput) -> Self {
        Self {
            inner: FileInner::Input(InputFile { device }),
        }
    }

    fn rtc(device: SharedRtc) -> Self {
        Self {
            inner: FileInner::Rtc(RtcFile { device }),
        }
    }

    fn kmsg() -> Self {
        Self {
            inner: FileInner::Kmsg(KmsgFile {
                cursor: Rc::new(Cell::new(0)),
            }),
        }
    }

    fn memfd() -> Self {
        Self {
            inner: FileInner::Memfd(MemfdFile {
                state: Rc::new(RefCell::new(MemfdState::new())),
                offset: Rc::new(Cell::new(0)),
            }),
        }
    }

    fn socket(state: Rc<RefCell<SocketState<'a>>>, end: usize) -> Self {
        Self {
            inner: FileInner::Socket(SocketFile { state, end }),
        }
    }

    fn net(backend: &'static dyn NetSockets, id: u64) -> Self {
        Self {
            inner: FileInner::Net(NetFile { backend, id }),
        }
    }

    /// Backend handle of an AF_INET socket descriptor.
    fn net_handle(&self) -> Option<(&'static dyn NetSockets, u64)> {
        match &self.inner {
            FileInner::Net(file) => Some((file.backend, file.id)),
            _ => None,
        }
    }

    fn dir(fs: Arc<dyn Fs + 'a>, ino: Inode) -> Self {
        Self {
            inner: FileInner::Dir(DirFile {
                fs,
                ino,
                cursor: Rc::new(Cell::new(0)),
            }),
        }
    }

    /// `true` when this descriptor refers to a directory.
    pub fn is_dir(&self) -> bool {
        matches!(&self.inner, FileInner::Dir(_))
    }

    /// `true` when this descriptor refers to a character device or console.
    pub fn is_device(&self) -> bool {
        matches!(
            &self.inner,
            FileInner::Null(_)
                | FileInner::Console(_)
                | FileInner::Framebuffer(_)
                | FileInner::Input(_)
                | FileInner::Rtc(_)
                | FileInner::Kmsg(_)
        )
    }

    /// `true` when this descriptor is one end of a pipe.
    pub fn is_pipe(&self) -> bool {
        matches!(&self.inner, FileInner::Pipe(_))
    }

    /// Clone this description, sharing offset/cursor (used by `dup`/`dup2`).
    pub fn try_clone(&self) -> Result<OpenFile<'a>, Errno> {
        Ok(Self {
            inner: match &self.inner {
                FileInner::File(file) => FileInner::File(file.clone()),
                FileInner::Dir(file) => FileInner::Dir(file.clone()),
                FileInner::Null(file) => FileInner::Null(*file),
                FileInner::Console(file) => FileInner::Console(file.clone()),
                FileInner::Pipe(file) => FileInner::Pipe(file.clone()),
                FileInner::Framebuffer(file) => FileInner::Framebuffer(file.clone()),
                FileInner::Input(file) => FileInner::Input(file.clone()),
                FileInner::Rtc(file) => FileInner::Rtc(file.clone()),
                FileInner::Kmsg(file) => FileInner::Kmsg(file.clone()),
                FileInner::Memfd(file) => FileInner::Memfd(file.clone()),
                FileInner::Socket(file) => FileInner::Socket(file.clone()),
                FileInner::Net(file) => FileInner::Net(NetFile {
                    backend: file.backend,
                    id: file.id,
                }),
            },
        })
    }

    /// Read the next `linux_dirent64` records of an open directory.
    pub fn readdir(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        match &mut self.inner {
            FileInner::Dir(dir) => {
                let cursor = dir.cursor.get();
                let written = dir.fs.readdir(dir.ino, cursor, out)?;
                if let Some(next) = crate::ramfs::last_dirent_off(out, written) {
                    dir.cursor.set(next);
                }
                Ok(written)
            }
            _ => Err(Errno::NotDir),
        }
    }

    /// Flush the filesystem metadata/data of this descriptor.
    pub fn fsync(&mut self) -> Result<(), Errno> {
        match &self.inner {
            FileInner::File(file) => file.fs.fsync(file.ino),
            FileInner::Dir(dir) => dir.fs.fsync(dir.ino),
            FileInner::Null(_)
            | FileInner::Console(_)
            | FileInner::Pipe(_)
            | FileInner::Input(_)
            | FileInner::Rtc(_)
            | FileInner::Kmsg(_)
            | FileInner::Memfd(_)
            | FileInner::Net(_)
            | FileInner::Socket(_) => Ok(()),
            FileInner::Framebuffer(file) => file.device.borrow_mut().flush(),
        }
    }

    /// `ftruncate(fd, len)` for regular files and memfds.
    pub fn ftruncate(&mut self, len: u64) -> Result<(), Errno> {
        match &mut self.inner {
            FileInner::File(file) => {
                if !file.writable {
                    return Err(Errno::BadF);
                }
                file.fs.truncate(file.ino, len)
            }
            FileInner::Memfd(file) => {
                let len = usize::try_from(len).map_err(|_| Errno::NoSpc)?;
                file.state.borrow_mut().resize(len)
            }
            _ => Err(Errno::Inval),
        }
    }

    /// `mmap(fd, offset)` window; `offset` is validated here.
    pub fn mmap(&mut self, offset: u64) -> Result<MmapInfo, Errno> {
        let info = self.mmap_info().ok_or(Errno::NotSupp)?;
        if offset >= info.len || info.len == 0 {
            return Err(Errno::Inval);
        }
        Ok(MmapInfo {
            phys: info.phys + offset,
            len: info.len - offset,
        })
    }

    /// Socket state and end, if this is a socket descriptor.
    fn socket_parts(&self) -> Option<(&Rc<RefCell<SocketState<'a>>>, usize)> {
        match &self.inner {
            FileInner::Socket(file) => Some((&file.state, file.end)),
            _ => None,
        }
    }

    /// Install a received message's descriptors into this file table.
    /// Handle a terminal `ioctl`. Regular files report `ENOTTY`.
    pub fn ioctl(&mut self, request: u64, arg: &mut [u8]) -> Result<(), Errno> {
        match &mut self.inner {
            FileInner::Console(file) => match &file.console {
                Some(console) => console
                    .try_borrow_mut()
                    .map_err(|_| Errno::Busy)?
                    .ioctl(request, arg),
                None => Err(Errno::NoDev),
            },
            FileInner::Framebuffer(file) => framebuffer_ioctl(&file.device, request, arg),
            FileInner::Kmsg(file) => kmsg_ioctl(file, request, arg),
            _ => Err(Errno::NotTy),
        }
    }
}

fn framebuffer_ioctl(
    device: &SharedFramebuffer,
    request: u64,
    arg: &mut [u8],
) -> Result<(), Errno> {
    match request {
        RKIO_FB_INFO => {
            if arg.len() < 24 {
                return Err(Errno::Inval);
            }
            let info = device.borrow().info();
            let mut bytes = [0u8; 24];
            bytes[0..4].copy_from_slice(&info.width.to_le_bytes());
            bytes[4..8].copy_from_slice(&info.height.to_le_bytes());
            bytes[8..12].copy_from_slice(&info.stride.to_le_bytes());
            bytes[12..16].copy_from_slice(&info.pixel_format.to_le_bytes());
            bytes[16..24].copy_from_slice(&info.base.to_le_bytes());
            arg[..24].copy_from_slice(&bytes);
            Ok(())
        }
        RKIO_FB_MODE_GET => {
            if arg.len() < 8 {
                return Err(Errno::Inval);
            }
            let (width, height) = device.borrow().mode();
            arg[..4].copy_from_slice(&width.to_le_bytes());
            arg[4..8].copy_from_slice(&height.to_le_bytes());
            Ok(())
        }
        RKIO_FB_MODE_SET => {
            if arg.len() < 8 {
                return Err(Errno::Inval);
            }
            let width = u32::from_le_bytes([arg[0], arg[1], arg[2], arg[3]]);
            let height = u32::from_le_bytes([arg[4], arg[5], arg[6], arg[7]]);
            device.borrow_mut().set_mode(width, height)
        }
        RKIO_FB_FLUSH => device.borrow_mut().flush(),
        _ => Err(Errno::NotTy),
    }
}

impl<'a> File for OpenFile<'a> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        match &mut self.inner {
            FileInner::File(file) => {
                if !file.readable {
                    return Err(Errno::BadF);
                }
                let offset = file.offset.get();
                let raw = file.fs.read(file.ino, offset, buf)?;
                let count = raw.min(buf.len());
                if raw > count {
                    rkos_log::logln!("vfs: fs read overran len={} used={}", buf.len(), raw);
                }
                file.offset
                    .set(offset.saturating_add(u64::try_from(count).unwrap_or(0)));
                Ok(count)
            }
            FileInner::Dir(_) => Err(Errno::IsDir),
            FileInner::Null(_) => Ok(0),
            FileInner::Console(file) => {
                if !file.readable {
                    return Err(Errno::BadF);
                }
                match &file.console {
                    Some(console) => console.try_borrow_mut().map_err(|_| Errno::Busy)?.read(buf),
                    None => Err(Errno::NoDev),
                }
            }
            FileInner::Pipe(pipe) => {
                if !pipe.read_end {
                    return Err(Errno::BadF);
                }
                if buf.is_empty() {
                    return Ok(0);
                }
                let mut state = pipe.buffer.borrow_mut();
                if state.data.is_empty() {
                    if state.writers == 0 {
                        return Ok(0); // EOF: last writer closed
                    }
                    return Err(Errno::Again);
                }
                let count = buf.len().min(state.data.len());
                for slot in buf.iter_mut().take(count) {
                    *slot = state.data.pop_front().unwrap_or(0);
                }
                Ok(count)
            }
            FileInner::Framebuffer(file) => {
                let info = file.device.borrow().info().to_bytes();
                let offset = usize::try_from(file.offset.get()).unwrap_or(0);
                if offset >= info.len() {
                    return Ok(0);
                }
                let count = buf.len().min(info.len() - offset);
                buf[..count].copy_from_slice(&info[offset..offset + count]);
                file.offset.set((offset + count) as u64);
                Ok(count)
            }
            FileInner::Input(file) => {
                if buf.is_empty() {
                    return Ok(0);
                }
                let read = file.device.borrow_mut().read_event(buf)?;
                if read == 0 {
                    return Err(Errno::Again);
                }
                Ok(read)
            }
            FileInner::Rtc(file) => {
                let time = file.device.borrow().now().to_bytes();
                let count = buf.len().min(time.len());
                buf[..count].copy_from_slice(&time[..count]);
                Ok(count)
            }
            FileInner::Kmsg(file) => {
                let mut line = [0u8; 256];
                match rkos_log::read_line(file.cursor.get(), &mut line) {
                    Some((seq, len)) => {
                        file.cursor.set(seq);
                        let len = line[..len]
                            .iter()
                            .position(|&byte| byte == 0)
                            .unwrap_or(len);
                        let text = &line[..len];
                        let mut count = 0usize;
                        for &byte in text {
                            if byte == b'\r' {
                                continue;
                            }
                            if count >= buf.len() {
                                break;
                            }
                            buf[count] = byte;
                            count += 1;
                        }
                        Ok(count)
                    }
                    None if rkos_log::readable(file.cursor.get()) => Err(Errno::Inval),
                    None => Err(Errno::Again),
                }
            }
            FileInner::Memfd(file) => {
                let offset = usize::try_from(file.offset.get()).unwrap_or(0);
                let state = file.state.borrow();
                let data = state.data();
                if offset >= data.len() {
                    return Ok(0);
                }
                let count = buf.len().min(data.len() - offset);
                buf[..count].copy_from_slice(&data[offset..offset + count]);
                file.offset.set((offset + count) as u64);
                Ok(count)
            }
            FileInner::Net(file) => file.backend.recv(file.id, buf),
            FileInner::Socket(file) => {
                if !file.readable() {
                    return if file.peer_open() {
                        Err(Errno::Again)
                    } else {
                        Ok(0)
                    };
                }
                let mut state = file.state.borrow_mut();
                let Some(message) = state.queues[file.end].pop_front() else {
                    return Ok(0);
                };
                let count = buf.len().min(message.data.len());
                buf[..count].copy_from_slice(&message.data[..count]);
                Ok(count)
            }
        }
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        match &mut self.inner {
            FileInner::File(file) => {
                if !file.writable {
                    return Err(Errno::BadF);
                }
                let offset = if file.append {
                    file.fs.stat(file.ino).map(|stat| stat.size).unwrap_or(0)
                } else {
                    file.offset.get()
                };
                let count = file.fs.write(file.ino, offset, buf)?;
                file.offset
                    .set(offset.saturating_add(u64::try_from(count).unwrap_or(0)));
                Ok(count)
            }
            FileInner::Dir(_) => Err(Errno::IsDir),
            FileInner::Null(_) => Ok(buf.len()),
            FileInner::Console(file) => {
                if !file.writable {
                    return Err(Errno::BadF);
                }
                match &file.console {
                    Some(console) => console
                        .try_borrow_mut()
                        .map_err(|_| Errno::Busy)?
                        .write(buf),
                    None => Err(Errno::NoDev),
                }
            }
            FileInner::Pipe(pipe) => {
                if pipe.read_end {
                    return Err(Errno::BadF);
                }
                let mut state = pipe.buffer.borrow_mut();
                if state.readers == 0 {
                    return Err(Errno::Pipe);
                }
                if buf.is_empty() {
                    return Ok(0);
                }
                if state.data.len() >= PIPE_CAPACITY {
                    return Err(Errno::Again);
                }
                let room = PIPE_CAPACITY - state.data.len();
                let count = buf.len().min(room);
                state.data.extend(buf[..count].iter().copied());
                Ok(count)
            }
            FileInner::Framebuffer(_)
            | FileInner::Input(_)
            | FileInner::Rtc(_)
            | FileInner::Kmsg(_) => Err(Errno::BadF),
            FileInner::Memfd(file) => {
                let offset = usize::try_from(file.offset.get()).unwrap_or(0);
                let end = offset.checked_add(buf.len()).ok_or(Errno::NoSpc)?;
                if end > MEMFD_CAPACITY {
                    return Err(Errno::NoSpc);
                }
                let mut state = file.state.borrow_mut();
                if end > state.len {
                    state.resize(end)?;
                }
                state.data_mut()[offset..end].copy_from_slice(buf);
                file.offset.set(end as u64);
                Ok(buf.len())
            }
            FileInner::Net(file) => file.backend.send(file.id, buf),
            FileInner::Socket(file) => {
                let mut state = file.state.borrow_mut();
                if state.open[1 - file.end] == 0 {
                    return Err(Errno::Pipe);
                }
                if state.queues[1 - file.end].len() >= SOCKET_QUEUE {
                    return Err(Errno::Again);
                }
                state.queues[1 - file.end].push_back(SocketMessage {
                    data: buf.to_vec(),
                    fds: Vec::new(),
                });
                Ok(buf.len())
            }
        }
    }

    fn seek(&mut self, offset: i64, whence: u32) -> Result<u64, Errno> {
        match &mut self.inner {
            FileInner::File(file) => {
                let base: i64 = match whence {
                    SEEK_SET => 0,
                    SEEK_CUR => i64::try_from(file.offset.get()).map_err(|_| Errno::Inval)?,
                    SEEK_END => i64::try_from(file.fs.stat(file.ino).map(|s| s.size).unwrap_or(0))
                        .map_err(|_| Errno::Inval)?,
                    _ => return Err(Errno::Inval),
                };
                let target = base.checked_add(offset).ok_or(Errno::Inval)?;
                if target < 0 {
                    return Err(Errno::Inval);
                }
                file.offset.set(target as u64);
                Ok(target as u64)
            }
            FileInner::Dir(dir) => {
                // The directory cursor is an entry index; only rewinding is
                // meaningful for getdents.
                if whence != SEEK_SET || offset != 0 {
                    return Err(Errno::Inval);
                }
                dir.cursor.set(0);
                Ok(0)
            }
            FileInner::Null(_) => Ok(0),
            FileInner::Memfd(file) => {
                let size = file.state.borrow().len as i64;
                let base = match whence {
                    SEEK_SET => 0,
                    SEEK_CUR => i64::try_from(file.offset.get()).map_err(|_| Errno::Inval)?,
                    SEEK_END => size,
                    _ => return Err(Errno::Inval),
                };
                let target = base.checked_add(offset).ok_or(Errno::Inval)?;
                if target < 0 {
                    return Err(Errno::Inval);
                }
                file.offset.set(target as u64);
                Ok(target as u64)
            }
            FileInner::Console(_)
            | FileInner::Pipe(_)
            | FileInner::Framebuffer(_)
            | FileInner::Input(_)
            | FileInner::Rtc(_)
            | FileInner::Kmsg(_)
            | FileInner::Net(_)
            | FileInner::Socket(_) => Err(Errno::SPipe),
        }
    }

    fn is_tty(&self) -> bool {
        matches!(&self.inner, FileInner::Console(_))
    }

    fn stat(&self) -> FileStat {
        match &self.inner {
            FileInner::File(file) => file.fs.stat(file.ino).unwrap_or_default(),
            FileInner::Dir(dir) => dir.fs.stat(dir.ino).unwrap_or_default(),
            FileInner::Null(_) | FileInner::Console(_) => FileStat {
                size: 0,
                mode: S_IFCHR | 0o666,
                ino: 0,
                nlink: 1,
                is_dir: false,
            },
            FileInner::Pipe(pipe) => FileStat {
                size: pipe.buffer.borrow().data.len() as u64,
                mode: S_IFIFO | 0o600,
                ino: 0,
                nlink: 1,
                is_dir: false,
            },
            FileInner::Framebuffer(_)
            | FileInner::Input(_)
            | FileInner::Rtc(_)
            | FileInner::Kmsg(_) => FileStat {
                size: 0,
                mode: S_IFCHR | 0o660,
                ino: 0,
                nlink: 1,
                is_dir: false,
            },
            FileInner::Memfd(file) => FileStat {
                size: file.state.borrow().len as u64,
                mode: S_IFREG | 0o600,
                ino: 0,
                nlink: 1,
                is_dir: false,
            },
            FileInner::Net(_) => FileStat {
                size: 0,
                mode: S_IFSOCK | 0o600,
                ino: 0,
                nlink: 1,
                is_dir: false,
            },
            FileInner::Socket(_) => FileStat {
                size: 0,
                mode: S_IFSOCK | 0o600,
                ino: 0,
                nlink: 1,
                is_dir: false,
            },
        }
    }

    fn poll(&mut self, events: u16) -> Result<u16, Errno> {
        let mut revents = 0u16;
        if let FileInner::Net(file) = &mut self.inner {
            return Ok(file.backend.poll(file.id, events));
        }
        match &mut self.inner {
            FileInner::Net(_) => {}
            FileInner::Null(_) => revents = events & (POLLIN | POLLOUT),
            FileInner::Console(file) => {
                if file.readable {
                    revents |= events & POLLIN;
                }
                if file.writable {
                    revents |= events & POLLOUT;
                }
            }
            FileInner::Pipe(pipe) => {
                let state = pipe.buffer.borrow();
                let readable = !state.data.is_empty()
                    || (!pipe.read_end && state.readers == 0)
                    || (pipe.read_end && state.writers == 0);
                if readable && pipe.read_end {
                    revents |= events & POLLIN;
                }
                if !pipe.read_end && state.data.len() < PIPE_CAPACITY && state.readers > 0 {
                    revents |= events & POLLOUT;
                }
                if pipe.read_end && state.writers == 0 {
                    revents |= POLLHUP;
                }
                if !pipe.read_end && state.readers == 0 {
                    revents |= POLLERR;
                }
            }
            FileInner::Framebuffer(_) | FileInner::Rtc(_) => revents = events & (POLLIN | POLLOUT),
            FileInner::Kmsg(file) => {
                if rkos_log::readable(file.cursor.get()) {
                    revents |= events & POLLIN;
                }
            }
            FileInner::Input(file) => {
                if file.device.borrow().poll_readable() {
                    revents |= events & POLLIN;
                }
            }
            FileInner::Memfd(_) => revents = events & (POLLIN | POLLOUT),
            FileInner::Socket(file) => {
                if file.readable() {
                    revents |= events & POLLIN;
                }
                if file.peer_open() {
                    revents |= events & POLLOUT;
                } else {
                    revents |= POLLHUP;
                }
            }
            FileInner::File(_) | FileInner::Dir(_) => revents = events & (POLLIN | POLLOUT),
        }
        Ok(revents)
    }

    fn mmap_info(&self) -> Option<MmapInfo> {
        match &self.inner {
            FileInner::Framebuffer(file) => {
                let info = file.device.borrow().info();
                (info.base != 0 && info.size != 0).then_some(MmapInfo {
                    phys: info.base,
                    len: info.size,
                })
            }
            FileInner::Memfd(file) => {
                let state = file.state.borrow();
                if state.base == 0 || state.len == 0 {
                    return None;
                }
                Some(MmapInfo {
                    phys: state.base,
                    len: state.mapped_len(),
                })
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// devfs
// ---------------------------------------------------------------------------

const DEVICES: &[(&str, Inode, DevId)] = &[
    ("console", 2, DevId::Console),
    ("null", 3, DevId::Null),
    ("tty", 4, DevId::Console),
    ("fb0", 5, DevId::Framebuffer),
    ("input0", 6, DevId::Input),
    ("rtc", 7, DevId::Rtc),
    ("kmsg", 8, DevId::Kmsg),
];

/// Minimal device filesystem: `/dev/console`, `/dev/null` and `/dev/tty`.
///
/// The console itself is owned by [`Vfs`] (see [`Vfs::set_console`]); the
/// nodes only describe the devices. `read` on `/dev/null` returns EOF, all
/// other device reads have to go through an open file description.
pub struct DevFs;

impl DevFs {
    pub fn new() -> Self {
        Self
    }
}

impl Default for DevFs {
    fn default() -> Self {
        Self::new()
    }
}

fn device_for(ino: Inode) -> Option<DevId> {
    DEVICES
        .iter()
        .find(|(_, number, _)| *number == ino)
        .map(|(_, _, dev)| *dev)
}

fn kmsg_ioctl(file: &mut KmsgFile, request: u64, arg: &mut [u8]) -> Result<(), Errno> {
    match request {
        RKIO_LOG_CLEAR => {
            rkos_log::clear();
            file.cursor.set(0);
            Ok(())
        }
        RKIO_LOG_WRITE => {
            // Accept either a plain UTF-8 line or the 8-byte `RkLogHeader`
            // followed by `len` text bytes (level in byte 6, len in byte 7).
            if arg.len() >= 8 {
                let level = arg[6];
                let len = arg[7] as usize;
                let structured = matches!(
                    level,
                    rkos_log::LEVEL_ERR
                        | rkos_log::LEVEL_WARN
                        | rkos_log::LEVEL_INFO
                        | rkos_log::LEVEL_DEBUG
                ) && len > 0
                    && len + 8 <= arg.len();
                if structured {
                    let text = core::str::from_utf8(&arg[8..8 + len]).map_err(|_| Errno::Inval)?;
                    rkos_log::writeln_meta(level, "user", format_args!("{}", text));
                    return Ok(());
                }
            }
            let text = core::str::from_utf8(arg).map_err(|_| Errno::Inval)?;
            let text = text.trim_end_matches('\0').trim_end_matches(['\r', '\n']);
            rkos_log::writeln_meta(rkos_log::LEVEL_INFO, "user", format_args!("{}", text));
            Ok(())
        }
        _ => Err(Errno::NotTy),
    }
}

impl Fs for DevFs {
    fn lookup(&self, path: &str) -> Result<Inode, Errno> {
        let path = path::normalize(path)?;
        if path == "/" {
            return Ok(ROOT_INO);
        }
        let mut components = path[1..].split('/');
        let name = components.next().unwrap_or("");
        if components.next().is_some() {
            return Err(Errno::NotDir);
        }
        DEVICES
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(_, ino, _)| *ino)
            .ok_or(Errno::NoEnt)
    }

    fn read(&self, ino: Inode, _off: u64, _buf: &mut [u8]) -> Result<usize, Errno> {
        match device_for(ino) {
            Some(DevId::Null) => Ok(0),
            Some(DevId::Console)
            | Some(DevId::Framebuffer)
            | Some(DevId::Input)
            | Some(DevId::Rtc)
            | Some(DevId::Kmsg) => Err(Errno::NotTy),
            None => Err(if ino == ROOT_INO {
                Errno::IsDir
            } else {
                Errno::NoEnt
            }),
        }
    }

    fn readdir(&self, ino: Inode, off: u64, out: &mut [u8]) -> Result<usize, Errno> {
        if ino != ROOT_INO {
            return Err(Errno::NotDir);
        }
        let mut entries = Vec::with_capacity(DEVICES.len() + 2);
        entries.push(crate::ramfs::RawEntry {
            name: String::from("."),
            ino: ROOT_INO,
            kind: FileKind::Directory,
        });
        entries.push(crate::ramfs::RawEntry {
            name: String::from(".."),
            ino: ROOT_INO,
            kind: FileKind::Directory,
        });
        for (name, ino, _) in DEVICES {
            entries.push(crate::ramfs::RawEntry {
                name: String::from(*name),
                ino: *ino,
                kind: FileKind::CharDevice(device_for(*ino).unwrap_or(DevId::Null)),
            });
        }
        crate::ramfs::encode_dir(&entries, off, out)
    }

    fn stat(&self, ino: Inode) -> Result<FileStat, Errno> {
        if ino == ROOT_INO {
            return Ok(FileStat {
                size: 0,
                mode: S_IFDIR | 0o755,
                ino,
                nlink: 2,
                is_dir: true,
            });
        }
        if device_for(ino).is_none() {
            return Err(Errno::NoEnt);
        }
        Ok(FileStat {
            size: 0,
            mode: S_IFCHR | 0o666,
            ino,
            nlink: 1,
            is_dir: false,
        })
    }

    fn kind(&self, ino: Inode) -> Result<FileKind, Errno> {
        if ino == ROOT_INO {
            return Ok(FileKind::Directory);
        }
        device_for(ino)
            .map(FileKind::CharDevice)
            .ok_or(Errno::NoEnt)
    }
}

impl From<DevFs> for Arc<dyn Fs> {
    fn from(fs: DevFs) -> Self {
        Arc::new(fs)
    }
}

// ---------------------------------------------------------------------------
// VFS facade
// ---------------------------------------------------------------------------

/// One entry returned by [`Vfs::list`] (path-based API for apps/shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VfsEntry {
    /// Base name (no slash).
    pub name: String,
    /// Absolute path inside the VFS namespace.
    pub path: String,
    pub ino: Inode,
    pub kind: FileKind,
    pub size: u64,
    pub mode: u32,
}

struct MountEntry<'a> {
    id: MountId,
    fs: Arc<dyn Fs + 'a>,
}

/// Mount table and path resolver.
///
/// A `Vfs` is cheap to move into a [`FileTableState`]; it owns the mounted
/// filesystems (via `Arc`) and the console handle used by `/dev/console`,
/// `/dev/tty` and the standard file descriptors.
pub struct Vfs<'a> {
    mounts: BTreeMap<String, MountEntry<'a>>,
    console: Option<SharedConsole>,
    framebuffer: Option<SharedFramebuffer>,
    input: Option<SharedInput>,
    rtc: Option<SharedRtc>,
    next_mount_id: MountId,
    registered_fs: BTreeMap<String, &'static rkos_module_abi::FsOps>,
}

impl<'a> Vfs<'a> {
    /// Create the default namespace: `/tmp`, `/run` (TmpFs) and `/dev`
    /// (DevFs). The root is mounted later with [`Vfs::mount_pkg`].
    pub fn new() -> Self {
        let mut vfs = Self::empty();
        let _ = vfs.mount_tmpfs_at("/tmp");
        let _ = vfs.mount_tmpfs_at("/run");
        let _ = vfs.mount_devfs_at("/dev");
        vfs
    }

    /// Create an empty mount table (without the default mounts).
    pub fn empty() -> Self {
        Self {
            mounts: BTreeMap::new(),
            console: None,
            framebuffer: None,
            input: None,
            rtc: None,
            next_mount_id: 1,
            registered_fs: BTreeMap::new(),
        }
    }

    /// Create a VFS with an RKPK package (`system.rkos`) as overlay root.
    pub fn from_pkg(pkg: rkos_pkg::Pkg<'a>) -> Result<Self, Errno> {
        let mut vfs = Self::new();
        vfs.mount_pkg(pkg)?;
        Ok(vfs)
    }

    /// Mount a parsed RKPK package as `/` (`PkgFs` lower layer, [`TmpFs`]
    /// upper layer, [`OverlayFs`]).
    pub fn mount_pkg(&mut self, pkg: rkos_pkg::Pkg<'a>) -> Result<(), Errno> {
        let lower: Arc<dyn Fs + 'a> = Arc::new(PkgFs::new(pkg));
        let upper: Arc<dyn Fs + 'a> = Arc::new(TmpFs::new());
        let overlay: Arc<dyn Fs + 'a> = Arc::new(OverlayFs::new(lower, upper));
        let id = self.new_mount_id();
        self.mounts
            .insert(String::from("/"), MountEntry { id, fs: overlay });
        rkos_log::logln!("vfs: system package mounted as overlay");
        self.ensure_all_mountpoints();
        Ok(())
    }

    /// Mount a filesystem at `path`; returns its [`MountId`]. Mount points are
    /// normalised and materialised as directories in the parent filesystem
    /// when that filesystem is writable.
    pub fn mount(&mut self, path: &str, fs: Arc<dyn Fs + 'a>) -> Result<MountId, Errno> {
        let path = path::normalize(path)?;
        let id = self.new_mount_id();
        self.mounts.insert(path.clone(), MountEntry { id, fs });
        self.ensure_mountpoint(&path);
        Ok(id)
    }

    /// Mount an empty writable [`TmpFs`] at `/tmp`.
    pub fn mount_tmpfs(&mut self) -> Result<MountId, Errno> {
        self.mount_tmpfs_at("/tmp")
    }

    /// Mount an empty writable [`TmpFs`] at `path`.
    pub fn mount_tmpfs_at(&mut self, path: &str) -> Result<MountId, Errno> {
        self.mount(path, Arc::new(TmpFs::new()))
    }

    /// Mount the device filesystem at `/dev`.
    pub fn mount_devfs(&mut self) -> Result<MountId, Errno> {
        self.mount_devfs_at("/dev")
    }

    /// Mount the device filesystem at `path`.
    pub fn mount_devfs_at(&mut self, path: &str) -> Result<MountId, Errno> {
        self.mount(path, Arc::new(DevFs::new()))
    }

    /// Mount a caller-provided [`RamFs`] (read-only through the VFS).
    pub fn mount_ramfs(&mut self, path: &str, fs: RamFs) -> Result<MountId, Errno> {
        self.mount(path, Arc::new(fs))
    }

    /// Register a filesystem table provided by a loadable module.
    ///
    /// The kernel's `KernelApi.register_fs` callback calls this; the table
    /// must live as long as the module (`'static`). Missing modules simply
    /// leave the filesystem unregistered.
    pub fn register_fs(
        &mut self,
        name: &str,
        ops: &'static rkos_module_abi::FsOps,
    ) -> Result<(), Errno> {
        self.registered_fs.insert(String::from(name), ops);
        Ok(())
    }

    /// Unregister a filesystem table (mounted instances stay alive).
    pub fn unregister_fs(&mut self, name: &str) -> Result<(), Errno> {
        self.registered_fs
            .remove(name)
            .map(|_| ())
            .ok_or(Errno::NoEnt)
    }

    /// Mount a module-registered filesystem at `path`.
    pub fn mount_module(&mut self, path: &str, name: &str) -> Result<MountId, Errno> {
        let ops = *self.registered_fs.get(name).ok_or(Errno::NoDev)?;
        self.mount(path, Arc::new(ModuleFs::new(ops)))
    }

    /// Mount a module-registered filesystem at `/disk`.
    pub fn mount_disk_module(&mut self, name: &str) -> Result<MountId, Errno> {
        let id = self.mount_module("/disk", name)?;
        rkos_log::logln!("vfs: /disk gemountet ({})", name);
        Ok(id)
    }

    /// Registered module filesystem names.
    pub fn registered_filesystems(&self) -> Vec<&str> {
        self.registered_fs.keys().map(String::as_str).collect()
    }

    /// Unmount by id (flushing the filesystem first).
    pub fn unmount(&mut self, id: MountId) -> Result<(), Errno> {
        let Some(path) = self
            .mounts
            .iter()
            .find(|(_, entry)| entry.id == id)
            .map(|(path, _)| path.clone())
        else {
            return Err(Errno::NoEnt);
        };
        if let Some(entry) = self.mounts.remove(&path) {
            let _ = entry.fs.fsync(entry.fs.root());
        }
        Ok(())
    }

    /// Install the console used by `/dev/console`, `/dev/tty` and fds 0-2.
    pub fn set_console(&mut self, console: SharedConsole) {
        self.console = Some(console);
    }

    /// Install the framebuffer exposed as `/dev/fb0`.
    pub fn set_framebuffer(&mut self, device: SharedFramebuffer) {
        self.framebuffer = Some(device);
    }

    /// Install the input source exposed as `/dev/input0`.
    pub fn set_input(&mut self, device: SharedInput) {
        self.input = Some(device);
    }

    /// Install the RTC exposed as `/dev/rtc`.
    pub fn set_rtc(&mut self, device: SharedRtc) {
        self.rtc = Some(device);
    }

    /// The installed console, if any.
    pub fn console(&self) -> Option<&SharedConsole> {
        self.console.as_ref()
    }

    /// Mount points, sorted.
    pub fn mount_points(&self) -> Vec<&str> {
        self.mounts.keys().map(String::as_str).collect()
    }

    /// Mount id at `path`, if any.
    pub fn mount_id(&self, path: &str) -> Option<MountId> {
        let path = path::normalize(path).ok()?;
        self.mounts.get(&path).map(|entry| entry.id)
    }

    /// `true` when no filesystem is mounted.
    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }

    fn new_mount_id(&mut self) -> MountId {
        let id = self.next_mount_id;
        self.next_mount_id = self.next_mount_id.wrapping_add(1).max(1);
        id
    }

    fn is_ancestor(mount_point: &str, path: &str) -> bool {
        mount_point == "/"
            || path == mount_point
            || (path.starts_with(mount_point)
                && path.as_bytes().get(mount_point.len()) == Some(&b'/'))
    }

    fn relative_path(mount_point: &str, path: &str) -> String {
        if mount_point == "/" {
            String::from(path)
        } else if path.len() == mount_point.len() {
            String::from("/")
        } else {
            String::from(&path[mount_point.len()..])
        }
    }

    fn resolve(&self, path: &str) -> Result<(&Arc<dyn Fs + 'a>, String), Errno> {
        let path = path::normalize(path)?;
        let mut best: Option<(&String, &Arc<dyn Fs + 'a>)> = None;
        for (mount_point, entry) in &self.mounts {
            if !Self::is_ancestor(mount_point, &path) {
                continue;
            }
            if best
                .as_ref()
                .map(|(current, _)| mount_point.len() > current.len())
                .unwrap_or(true)
            {
                best = Some((mount_point, &entry.fs));
            }
        }
        let Some((mount_point, fs)) = best else {
            return Err(Errno::NoEnt);
        };
        Ok((fs, Self::relative_path(mount_point, &path)))
    }

    fn parent_mount(&self, path: &str) -> Option<(String, Arc<dyn Fs + 'a>)> {
        let mut best: Option<(&String, &Arc<dyn Fs + 'a>)> = None;
        for (mount_point, entry) in &self.mounts {
            if mount_point == path || !Self::is_ancestor(mount_point, path) {
                continue;
            }
            if best
                .as_ref()
                .map(|(current, _)| mount_point.len() > current.len())
                .unwrap_or(true)
            {
                best = Some((mount_point, &entry.fs));
            }
        }
        best.map(|(mount_point, fs)| (mount_point.clone(), fs.clone()))
    }

    fn ensure_mountpoint(&self, path: &str) {
        if path == "/" {
            self.ensure_all_mountpoints();
            return;
        }
        let Some((parent, fs)) = self.parent_mount(path) else {
            return;
        };
        if !fs.is_writable() {
            return;
        }
        let relative = Self::relative_path(&parent, path);
        let _ = mkdir_all(&fs, &relative);
    }

    fn ensure_all_mountpoints(&self) {
        let Some(root) = self.mounts.get("/").map(|entry| entry.fs.clone()) else {
            return;
        };
        if !root.is_writable() {
            return;
        }
        let mount_points: Vec<String> = self
            .mounts
            .keys()
            .filter(|path| path.as_str() != "/")
            .cloned()
            .collect();
        for path in mount_points {
            let _ = mkdir_all(&root, &path);
        }
    }

    /// Resolve a path across mounts; returns the filesystem and its local
    /// inode. Inode numbers are only meaningful together with that filesystem.
    pub fn lookup(&self, path: &str) -> Result<(Arc<dyn Fs + 'a>, Inode), Errno> {
        let (fs, relative) = self.resolve(path)?;
        let ino = fs.lookup(&relative)?;
        Ok((fs.clone(), ino))
    }

    /// Open `path` (`O_RDONLY`.. flags) and return a boxed description.
    pub fn open(&self, path: &str, flags: u32) -> Result<Box<dyn File + 'a>, Errno> {
        Ok(Box::new(self.open_file(path, flags)?))
    }

    /// Open `path` with the default creation mode `0644`.
    pub fn open_file(&self, path: &str, flags: u32) -> Result<OpenFile<'a>, Errno> {
        self.open_file_mode(path, flags, 0o644)
    }

    /// Open `path`; supports `O_CREAT/O_EXCL/O_TRUNC/O_APPEND/O_DIRECTORY` and
    /// `O_RDONLY/O_WRONLY/O_RDWR`.
    pub fn open_file_mode(&self, path: &str, flags: u32, mode: u32) -> Result<OpenFile<'a>, Errno> {
        let path = path::normalize(path)?;
        let (fs, relative) = self.resolve(&path)?;
        let fs = fs.clone();
        let access = flags & O_ACCMODE;
        let ino = match fs.lookup(&relative) {
            Ok(ino) => {
                if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                    return Err(Errno::Exists);
                }
                ino
            }
            Err(Errno::NoEnt) => {
                if flags & O_CREAT == 0 {
                    return Err(Errno::NoEnt);
                }
                if !fs.is_writable() {
                    return Err(Errno::Rofs);
                }
                fs.create(&relative, mode)?
            }
            Err(error) => return Err(error),
        };
        let kind = fs.kind(ino)?;
        if flags & O_DIRECTORY != 0 && kind != FileKind::Directory {
            return Err(Errno::NotDir);
        }
        match kind {
            FileKind::Directory => {
                if access != O_RDONLY || flags & O_TRUNC != 0 {
                    return Err(Errno::IsDir);
                }
                Ok(OpenFile::dir(fs, ino))
            }
            FileKind::Regular => {
                let writable = access == O_WRONLY || access == O_RDWR;
                if writable && !fs.is_writable() {
                    return Err(Errno::Rofs);
                }
                if flags & O_TRUNC != 0 {
                    if !fs.is_writable() {
                        return Err(Errno::Rofs);
                    }
                    if !writable {
                        return Err(Errno::Access);
                    }
                    fs.truncate(ino, 0)?;
                }
                Ok(OpenFile::file(
                    fs,
                    ino,
                    access != O_WRONLY,
                    writable,
                    flags & O_APPEND != 0,
                ))
            }
            FileKind::CharDevice(DevId::Null) => Ok(OpenFile {
                inner: FileInner::Null(NullFile),
            }),
            FileKind::CharDevice(DevId::Console) => {
                let Some(console) = &self.console else {
                    return Err(Errno::NoDev);
                };
                Ok(OpenFile::console(
                    Some(console.clone()),
                    access != O_WRONLY,
                    access != O_RDONLY,
                ))
            }
            FileKind::CharDevice(DevId::Framebuffer) => {
                let Some(device) = &self.framebuffer else {
                    return Err(Errno::NoDev);
                };
                Ok(OpenFile::framebuffer(device.clone()))
            }
            FileKind::CharDevice(DevId::Input) => {
                let Some(device) = &self.input else {
                    return Err(Errno::NoDev);
                };
                Ok(OpenFile::input(device.clone()))
            }
            FileKind::CharDevice(DevId::Rtc) => {
                let Some(device) = &self.rtc else {
                    return Err(Errno::NoDev);
                };
                Ok(OpenFile::rtc(device.clone()))
            }
            FileKind::CharDevice(DevId::Kmsg) => Ok(OpenFile::kmsg()),
        }
    }

    /// Open `path` relative to `cwd` (absolute paths ignore `cwd`).
    pub fn open_at(&self, cwd: &str, path: &str, flags: u32) -> Result<Box<dyn File + 'a>, Errno> {
        self.open(&path::join(cwd, path)?, flags)
    }

    /// [`Vfs::open_file`] with an explicit working directory.
    pub fn open_file_at(&self, cwd: &str, path: &str, flags: u32) -> Result<OpenFile<'a>, Errno> {
        self.open_file(&path::join(cwd, path)?, flags)
    }

    /// Metadata of `path`.
    pub fn stat(&self, path: &str) -> Result<FileStat, Errno> {
        let (fs, relative) = self.resolve(path)?;
        let ino = fs.lookup(&relative)?;
        fs.stat(ino)
    }

    /// Read a file at a byte offset.
    pub fn read(&self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let (fs, relative) = self.resolve(path)?;
        let ino = fs.lookup(&relative)?;
        let raw = fs.read(ino, offset, buf)?;
        let count = raw.min(buf.len());
        if raw > count {
            rkos_log::logln!("vfs: fs read overran len={} used={}", buf.len(), raw);
        }
        Ok(count)
    }

    /// Fill `out` with `linux_dirent64` records of the directory `path`.
    pub fn readdir(&self, path: &str, off: u64, out: &mut [u8]) -> Result<usize, Errno> {
        let (fs, relative) = self.resolve(path)?;
        let ino = fs.lookup(&relative)?;
        fs.readdir(ino, off, out)
    }

    /// List a directory through the path API (without `FileTable`).
    pub fn list(&self, path: &str) -> Result<Vec<VfsEntry>, Errno> {
        let path = path::normalize(path)?;
        let (fs, relative) = self.resolve(&path)?;
        let ino = fs.lookup(&relative)?;
        let entries = fs.entries(ino)?;
        let mut result = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.name == "." || entry.name == ".." {
                continue;
            }
            let stat = fs.stat(entry.ino).unwrap_or_default();
            let child_path = if path == "/" {
                alloc::format!("/{}", entry.name)
            } else {
                alloc::format!("{path}/{}", entry.name)
            };
            result.push(VfsEntry {
                name: entry.name,
                path: child_path,
                ino: entry.ino,
                kind: entry.kind,
                size: stat.size,
                mode: stat.mode,
            });
        }
        result.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(result)
    }

    /// [`Vfs::stat`] with an explicit working directory.
    pub fn stat_at(&self, cwd: &str, path: &str) -> Result<FileStat, Errno> {
        self.stat(&path::join(cwd, path)?)
    }

    /// [`Vfs::readdir`] with an explicit working directory.
    pub fn readdir_at(
        &self,
        cwd: &str,
        path: &str,
        off: u64,
        out: &mut [u8],
    ) -> Result<usize, Errno> {
        self.readdir(&path::join(cwd, path)?, off, out)
    }

    /// Read a whole file; fails with `EISDIR` for directories.
    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, Errno> {
        let stat = self.stat(path)?;
        if stat.is_dir {
            return Err(Errno::IsDir);
        }
        let size = usize::try_from(stat.size).map_err(|_| Errno::Inval)?;
        if size > MAX_READ_SIZE {
            return Err(Errno::NoMem);
        }
        let mut out = alloc::vec![0u8; size];
        let mut offset = 0usize;
        while offset < size {
            let remaining = size - offset;
            let written = self.read(path, offset as u64, &mut out[offset..])?;
            if written == 0 {
                // A short read must never silently turn into trailing zeroes.
                return Err(Errno::Io);
            }
            if written > remaining {
                rkos_log::logln!(
                    "vfs: read_file overran size={} offset={} used={}",
                    size,
                    offset,
                    written
                );
                return Err(Errno::Io);
            }
            offset += written;
        }
        Ok(out)
    }

    /// Create/truncate a file, write `data` and flush.
    pub fn write_file(&self, path: &str, data: &[u8]) -> Result<(), Errno> {
        let mut file = self.open_file_mode(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)?;
        let mut offset = 0usize;
        while offset < data.len() {
            let written = file.write(&data[offset..])?;
            if written == 0 {
                return Err(Errno::NoSpc);
            }
            offset += written;
        }
        file.fsync()
    }

    /// Create a regular file (fails with `EEXIST` if it exists).
    pub fn create(&self, path: &str, mode: u32) -> Result<Inode, Errno> {
        let (fs, relative) = self.resolve(path)?;
        if !fs.is_writable() {
            return Err(Errno::Rofs);
        }
        fs.create(&relative, mode)
    }

    /// Create a directory.
    ///
    /// The new directory is flushed before returning: a directory has no file
    /// descriptor whose `close` could persist it, and the FAT module keeps a
    /// write-back sector cache, so without the explicit flush a freshly
    /// created directory was lost on shutdown (it existed in RAM but never
    /// reached the disk).
    pub fn mkdir(&self, path: &str, mode: u32) -> Result<Inode, Errno> {
        let (fs, relative) = self.resolve(path)?;
        if !fs.is_writable() {
            return Err(Errno::Rofs);
        }
        let ino = fs.mkdir(&relative, mode)?;
        flush_metadata(fs)?;
        Ok(ino)
    }

    /// Remove a file or an empty directory (mount points are protected).
    pub fn remove(&self, path: &str) -> Result<(), Errno> {
        let path = path::normalize(path)?;
        if self.mounts.contains_key(&path) {
            return Err(Errno::Busy);
        }
        let (fs, relative) = self.resolve(&path)?;
        fs.unlink(&relative)?;
        flush_metadata(fs)
    }

    /// Rename/move a path; `EXDEV` across mount points.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        let from = path::normalize(from)?;
        let to = path::normalize(to)?;
        if self.mounts.contains_key(&from) || self.mounts.contains_key(&to) {
            return Err(Errno::Busy);
        }
        let (from_fs, from_rel) = self.resolve(&from)?;
        let (to_fs, to_rel) = self.resolve(&to)?;
        if !Arc::ptr_eq(from_fs, to_fs) {
            return Err(Errno::Xdev);
        }
        from_fs.rename(&from_rel, &to_rel)?;
        flush_metadata(from_fs)
    }

    /// Flush the filesystem backing `path`.
    pub fn fsync(&self, path: &str) -> Result<(), Errno> {
        let (fs, relative) = self.resolve(path)?;
        let ino = fs.lookup(&relative)?;
        fs.fsync(ino)
    }

    /// [`Vfs::read_file`] with an explicit working directory.
    pub fn read_file_at(&self, cwd: &str, path: &str) -> Result<Vec<u8>, Errno> {
        self.read_file(&path::join(cwd, path)?)
    }

    /// `true` when `path` exists.
    pub fn exists(&self, path: &str) -> bool {
        self.stat(path).is_ok()
    }

    /// `true` when `path` exists and is a directory.
    pub fn is_dir(&self, path: &str) -> bool {
        self.stat(path).map(|stat| stat.is_dir).unwrap_or(false)
    }

    /// `true` when `path` exists and is a regular file.
    pub fn is_file(&self, path: &str) -> bool {
        self.stat(path)
            .map(|stat| !stat.is_dir && stat.mode & S_IFMT == S_IFREG)
            .unwrap_or(false)
    }
}

impl Default for Vfs<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Flush a metadata change (`mkdir`/`unlink`/`rename`) on `fs`.
///
/// Unlike file writes there is no descriptor whose `close` flushes the change,
/// and filesystems such as the FAT module keep a write-back sector cache. The
/// root inode is used because the only thing the flush needs is the backing
/// filesystem (the FAT module ignores the inode and writes all dirty sectors).
fn flush_metadata<'a>(fs: &Arc<dyn Fs + 'a>) -> Result<(), Errno> {
    fs.fsync(fs.root())
}

/// Create `path` and all missing parents inside `fs` (mount points).
fn mkdir_all<'a>(fs: &Arc<dyn Fs + 'a>, path: &str) -> Result<(), Errno> {
    let mut prefix = String::new();
    for component in path.split('/').filter(|part| !part.is_empty()) {
        prefix.push('/');
        prefix.push_str(component);
        match fs.lookup(&prefix) {
            Ok(ino) => {
                if !fs.stat(ino)?.is_dir {
                    return Err(Errno::NotDir);
                }
            }
            Err(Errno::NoEnt) => match fs.mkdir(&prefix, 0o755) {
                Ok(_) | Err(Errno::Exists) => {}
                Err(error) => return Err(error),
            },
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// File descriptor table
// ---------------------------------------------------------------------------

/// Per-process file descriptor table.
///
/// Descriptors 0, 1 and 2 are the console (read-only, write-only, write-only);
/// new files are allocated from 3 upwards. `close` may also close 0-2 and
/// `dup2` may target them, matching Linux.
pub struct FileTableState<'a> {
    vfs: Vfs<'a>,
    files: BTreeMap<i32, OpenFile<'a>>,
    /// Bound AF_UNIX paths -> listening descriptor.
    socket_paths: BTreeMap<String, i32>,
    /// Accepted-but-not-yet-returned peer ends per listener.
    listeners: BTreeMap<i32, VecDeque<OpenFile<'a>>>,
    /// AF_INET backend (installed by the kernel, `None` in host tests).
    net: Option<&'static dyn NetSockets>,
}

impl<'a> FileTableState<'a> {
    /// Build a table over `vfs`; the console installed in the VFS becomes
    /// fds 0-2 (fds exist even without a console, they just fail with
    /// `ENODEV`).
    pub fn new(vfs: Vfs<'a>) -> Self {
        let console = vfs.console.clone();
        let mut files = BTreeMap::new();
        files.insert(0, OpenFile::console(console.clone(), true, false));
        files.insert(1, OpenFile::console(console.clone(), false, true));
        files.insert(2, OpenFile::console(console, false, true));
        Self {
            vfs,
            files,
            socket_paths: BTreeMap::new(),
            listeners: BTreeMap::new(),
            net: None,
        }
    }

    /// Build a table and install `console` in the VFS at the same time.
    pub fn with_console(mut vfs: Vfs<'a>, console: SharedConsole) -> Self {
        vfs.set_console(console);
        Self::new(vfs)
    }

    /// Install the AF_INET backend (kernel `NetSockets` implementation).
    pub fn set_net(&mut self, net: &'static dyn NetSockets) {
        self.net = Some(net);
    }

    pub fn vfs(&self) -> &Vfs<'a> {
        &self.vfs
    }

    pub fn vfs_mut(&mut self) -> &mut Vfs<'a> {
        &mut self.vfs
    }

    /// Close every user descriptor and forget every bound AF_UNIX path.
    ///
    /// This is the descriptor half of the userland restart: fds 0-2 are
    /// recreated against the current console, everything else (files, pipes,
    /// sockets, memfds) is dropped, so the next generation cannot inherit a
    /// pipe, a memfd or the old `/run/de.sock` binding.
    pub fn reset_user_fds(&mut self) {
        for file in self.files.values() {
            if let Some((backend, id)) = file.net_handle() {
                backend.close(id);
            }
        }
        self.files.clear();
        self.socket_paths.clear();
        self.listeners.clear();
        let console = self.vfs.console().cloned();
        self.files
            .insert(0, OpenFile::console(console.clone(), true, false));
        self.files
            .insert(1, OpenFile::console(console.clone(), false, true));
        self.files
            .insert(2, OpenFile::console(console, false, true));
    }

    /// The console behind fds 0-2 and `/dev/console`, if installed.
    pub fn console(&self) -> Option<SharedConsole> {
        self.vfs.console.clone()
    }

    /// `true` when `fd` is currently open.
    pub fn is_open(&self, fd: i32) -> bool {
        self.files.contains_key(&fd)
    }

    /// Number of open descriptors.
    pub fn open_count(&self) -> usize {
        self.files.len()
    }

    /// `getdents64` for a directory descriptor.
    pub fn readdir(&mut self, fd: i32, out: &mut [u8]) -> Result<usize, Errno> {
        self.files.get_mut(&fd).ok_or(Errno::BadF)?.readdir(out)
    }

    /// `ioctl` for a descriptor (`TCGETS`/`TCSETS` on a terminal).
    ///
    /// This is the safe slice-based API. The [`FileTable::ioctl`]
    /// implementation takes a kernel buffer address, validates the descriptor
    /// and forwards here; see that method for the raw-pointer contract.
    pub fn ioctl(&mut self, fd: i32, request: u64, arg: &mut [u8]) -> Result<(), Errno> {
        self.files
            .get_mut(&fd)
            .ok_or(Errno::BadF)?
            .ioctl(request, arg)
    }

    /// `fsync(fd)` for a regular file or directory.
    pub fn fsync(&mut self, fd: i32) -> Result<(), Errno> {
        self.files.get_mut(&fd).ok_or(Errno::BadF)?.fsync()
    }

    /// `mmap(fd, offset)` for a device/memfd descriptor.
    pub fn mmap(&mut self, fd: i32, offset: u64) -> Result<MmapInfo, Errno> {
        self.files.get_mut(&fd).ok_or(Errno::BadF)?.mmap(offset)
    }

    fn socket_parts(&self, fd: i32) -> Result<(Rc<RefCell<SocketState<'a>>>, usize), Errno> {
        let file = self.files.get(&fd).ok_or(Errno::BadF)?;
        let Some((state, end)) = file.socket_parts() else {
            return Err(Errno::NotSock);
        };
        Ok((state.clone(), end))
    }

    /// Install an already constructed description at a specific descriptor.
    /// Used by tests and by the `pipe`/device setup code.
    pub fn install(&mut self, fd: i32, file: OpenFile<'a>) -> Result<(), Errno> {
        if !(0..MAX_FDS).contains(&fd) {
            return Err(Errno::BadF);
        }
        self.files.insert(fd, file);
        Ok(())
    }

    fn allocate(&mut self, file: OpenFile<'a>) -> Result<i32, Errno> {
        let mut fd = 3;
        while fd < MAX_FDS && self.files.contains_key(&fd) {
            fd += 1;
        }
        if fd >= MAX_FDS {
            return Err(Errno::NFile);
        }
        self.files.insert(fd, file);
        Ok(fd)
    }
}

impl<'a> FileTable for FileTableState<'a> {
    fn open(&mut self, path: &str, flags: u32, _mode: u32) -> Result<i32, Errno> {
        let file = self.vfs.open_file_mode(path, flags, _mode)?;
        self.allocate(file)
    }

    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), Errno> {
        self.vfs.mkdir(path, mode).map(|_| ())
    }

    fn close(&mut self, fd: i32) -> Result<(), Errno> {
        // Flush before dropping the description: the FAT module keeps a
        // write-back cache, so a plain close must not lose the last write even
        // when the app never calls `fsync`. A failing fsync never blocks close.
        let mut file = self.files.remove(&fd).ok_or(Errno::BadF)?;
        if let Some((backend, id)) = file.net_handle() {
            backend.close(id);
        }
        let _ = file.fsync();
        self.listeners.remove(&fd);
        self.socket_paths.retain(|_, listener| *listener != fd);
        Ok(())
    }

    fn fsync(&mut self, fd: i32) -> Result<(), Errno> {
        self.files.get_mut(&fd).ok_or(Errno::BadF)?.fsync()
    }

    fn fd(&mut self, fd: i32) -> Result<&mut dyn File, Errno> {
        let open = self.files.len();
        match self.files.get_mut(&fd) {
            Some(file) => Ok(file as &mut dyn File),
            None => {
                rkos_log::logln!("vfs: fd {} missing (open fds={})", fd, open);
                Err(Errno::BadF)
            }
        }
    }

    fn dup(&mut self, fd: i32) -> Result<i32, Errno> {
        let file = self.files.get(&fd).ok_or(Errno::BadF)?.try_clone()?;
        self.allocate(file)
    }

    fn dup2(&mut self, old: i32, new: i32) -> Result<i32, Errno> {
        if !(0..MAX_FDS).contains(&new) {
            return Err(Errno::BadF);
        }
        if !self.files.contains_key(&old) {
            return Err(Errno::BadF);
        }
        if old == new {
            return Ok(new);
        }
        let file = self.files.get(&old).ok_or(Errno::BadF)?.try_clone()?;
        self.files.insert(new, file);
        Ok(new)
    }

    fn readdir(&mut self, fd: i32, out: &mut [u8]) -> Result<usize, Errno> {
        FileTableState::readdir(self, fd, out)
    }

    fn ioctl(&mut self, fd: i32, request: u64, arg: u64) -> Result<u64, Errno> {
        let length = if request == RKIO_LOG_CLEAR {
            0
        } else if request == RKIO_LOG_WRITE {
            KMSG_WRITE_MAX
        } else {
            let Some(length) = abi_ioctl::buffer_len(request) else {
                return Err(Errno::NotTy);
            };
            length
        };
        if !self.files.contains_key(&fd) {
            return Err(Errno::BadF);
        }
        if length == 0 {
            FileTableState::ioctl(self, fd, request, &mut [])?;
            return Ok(0);
        }
        if arg == 0 {
            return Err(Errno::Fault);
        }
        // SAFETY: the contract of `FileTable::ioctl` says `arg` points to a
        // kernel buffer of `length` bytes; the syscall layer validated/copied
        // the userspace buffer before calling. `length` is a fixed size from
        // `rkos_linux_abi::ioctl`, never user-controlled.
        let buffer = unsafe { core::slice::from_raw_parts_mut(arg as *mut u8, length) };
        FileTableState::ioctl(self, fd, request, buffer)?;
        Ok(0)
    }

    fn memfd_create(&mut self, _name: &str, _flags: u32) -> Result<i32, Errno> {
        self.allocate(OpenFile::memfd())
    }

    fn ftruncate(&mut self, fd: i32, len: u64) -> Result<(), Errno> {
        self.files.get_mut(&fd).ok_or(Errno::BadF)?.ftruncate(len)
    }

    fn mmap(&mut self, fd: i32, offset: u64) -> Result<MmapInfo, Errno> {
        FileTableState::mmap(self, fd, offset)
    }

    fn socket(&mut self, domain: i32, type_: i32, protocol: i32) -> Result<i32, Errno> {
        if domain != rkos_linux_abi::socket::AF_UNIX
            || !matches!(
                type_,
                rkos_linux_abi::socket::SOCK_STREAM
                    | rkos_linux_abi::socket::SOCK_DGRAM
                    | rkos_linux_abi::socket::SOCK_SEQPACKET
            )
            || protocol != 0
        {
            return Err(Errno::NotSupp);
        }
        let state = Rc::new(RefCell::new(SocketState {
            queues: [VecDeque::new(), VecDeque::new()],
            open: [1, 0],
        }));
        self.allocate(OpenFile::socket(state, 0))
    }

    fn socket_inet(&mut self, type_: i32, protocol: i32) -> Result<i32, Errno> {
        let backend = self.net.ok_or(Errno::NoSys)?;
        let id = backend.socket(type_, protocol)?;
        self.allocate(OpenFile::net(backend, id))
    }

    fn connect_inet(&mut self, fd: i32, addr: [u8; 4], port: u16) -> Result<(), Errno> {
        let (backend, id) = self
            .files
            .get(&fd)
            .ok_or(Errno::BadF)?
            .net_handle()
            .ok_or(Errno::NotSock)?;
        backend.connect(id, addr, port)
    }

    fn is_net_socket(&self, fd: i32) -> bool {
        self.files
            .get(&fd)
            .is_some_and(|file| file.net_handle().is_some())
    }

    fn bind(&mut self, fd: i32, path: &str) -> Result<(), Errno> {
        if !path.starts_with('/') || path.len() > rkos_linux_abi::socket::SUN_PATH_MAX {
            return Err(Errno::Inval);
        }
        let _ = self.socket_parts(fd)?;
        if self.socket_paths.contains_key(path) {
            return Err(Errno::Exists);
        }
        self.socket_paths.insert(String::from(path), fd);
        Ok(())
    }

    fn listen(&mut self, fd: i32, backlog: i32) -> Result<(), Errno> {
        let _ = self.socket_parts(fd)?;
        if !self.socket_paths.values().any(|listener| *listener == fd) {
            return Err(Errno::Inval);
        }
        let _ = backlog;
        self.listeners.entry(fd).or_default();
        Ok(())
    }

    fn accept(&mut self, fd: i32, _flags: i32) -> Result<i32, Errno> {
        if !self.listeners.contains_key(&fd) {
            return Err(Errno::NotSock);
        }
        let server = self
            .listeners
            .get_mut(&fd)
            .and_then(|queue| queue.pop_front())
            .ok_or(Errno::Again)?;
        self.allocate(server)
    }

    fn connect(&mut self, fd: i32, path: &str) -> Result<(), Errno> {
        let listener = *self.socket_paths.get(path).ok_or(Errno::NoEnt)?;
        if !self.listeners.contains_key(&listener) {
            return Err(Errno::ConnReset);
        }
        if self
            .listeners
            .get(&listener)
            .map(|queue| queue.len() >= SOCKET_QUEUE)
            .unwrap_or(false)
        {
            return Err(Errno::Again);
        }
        let _ = self.files.get(&fd).ok_or(Errno::BadF)?;
        let state = Rc::new(RefCell::new(SocketState {
            queues: [VecDeque::new(), VecDeque::new()],
            open: [1, 1],
        }));
        let client = OpenFile::socket(state.clone(), 0);
        let server = OpenFile::socket(state, 1);
        *self.files.get_mut(&fd).ok_or(Errno::BadF)? = client;
        if let Some(queue) = self.listeners.get_mut(&listener) {
            queue.push_back(server);
        }
        Ok(())
    }

    fn socketpair(&mut self, domain: i32, type_: i32, protocol: i32) -> Result<(i32, i32), Errno> {
        if domain != rkos_linux_abi::socket::AF_UNIX
            || !matches!(
                type_,
                rkos_linux_abi::socket::SOCK_STREAM
                    | rkos_linux_abi::socket::SOCK_DGRAM
                    | rkos_linux_abi::socket::SOCK_SEQPACKET
            )
            || protocol != 0
        {
            return Err(Errno::NotSupp);
        }
        let state = Rc::new(RefCell::new(SocketState {
            queues: [VecDeque::new(), VecDeque::new()],
            open: [1, 1],
        }));
        let first = self.allocate(OpenFile::socket(state.clone(), 0))?;
        let second = match self.allocate(OpenFile::socket(state, 1)) {
            Ok(fd) => fd,
            Err(error) => {
                self.files.remove(&first);
                return Err(error);
            }
        };
        Ok((first, second))
    }

    fn sendmsg(&mut self, fd: i32, data: &[u8], fds: &[i32], _flags: u64) -> Result<usize, Errno> {
        if let Some((backend, id)) = self.files.get(&fd).and_then(|file| file.net_handle()) {
            return backend.send(id, data);
        }
        let (state, end) = self.socket_parts(fd)?;
        let mut carried = Vec::with_capacity(fds.len());
        for fd in fds {
            let file = self.files.get(fd).ok_or(Errno::BadF)?.try_clone()?;
            carried.push(file);
        }
        let mut state = state.borrow_mut();
        if state.open[1 - end] == 0 {
            return Err(Errno::Pipe);
        }
        if state.queues[1 - end].len() >= SOCKET_QUEUE {
            return Err(Errno::Again);
        }
        state.queues[1 - end].push_back(SocketMessage {
            data: data.to_vec(),
            fds: carried,
        });
        Ok(data.len())
    }

    fn recvmsg(
        &mut self,
        fd: i32,
        data: &mut [u8],
        fds: &mut [i32],
        _flags: u64,
    ) -> Result<(usize, usize), Errno> {
        if let Some((backend, id)) = self.files.get(&fd).and_then(|file| file.net_handle()) {
            return backend.recv(id, data).map(|count| (count, 0));
        }
        let (state, end) = self.socket_parts(fd)?;
        let message = {
            let mut state = state.borrow_mut();
            state.queues[end].pop_front()
        };
        let Some(message) = message else {
            let peer_open = state.borrow().open[1 - end] > 0;
            return if peer_open {
                Err(Errno::Again)
            } else {
                Ok((0, 0))
            };
        };
        let count = data.len().min(message.data.len());
        data[..count].copy_from_slice(&message.data[..count]);
        let total_fds = message.fds.len();
        let mut installed = 0usize;
        for file in message.fds {
            if installed >= fds.len() {
                break; // extra descriptors are dropped; caller sets MSG_CTRUNC
            }
            match self.allocate(file) {
                Ok(new_fd) => {
                    fds[installed] = new_fd;
                    installed += 1;
                }
                Err(_) => break,
            }
        }
        Ok((count, total_fds))
    }

    fn pipe(&mut self) -> Result<(i32, i32), Errno> {
        let buffer = Rc::new(RefCell::new(PipeBuffer {
            data: VecDeque::new(),
            readers: 1,
            writers: 1,
        }));
        let read_fd = self.allocate(OpenFile::pipe(buffer.clone(), true))?;
        let write = OpenFile::pipe(buffer, false);
        let write_fd = match self.allocate(write) {
            Ok(fd) => fd,
            Err(error) => {
                self.files.remove(&read_fd);
                return Err(error);
            }
        };
        Ok((read_fd, write_fd))
    }
}
