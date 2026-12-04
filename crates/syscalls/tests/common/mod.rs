//! Shared host-test mocks for the syscall table.
//!
//! Everything is `Vec`-based: a two-window user address space, a console, a
//! file table with in-memory files, an fb0 device, AF_UNIX socket pairs and a
//! process mock that records sleeps/fork/exec/wait instead of blocking.
#![allow(dead_code)]

use std::cell::UnsafeCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Once;

use rkos_linux_abi::ioctl::{
    FBIOGET_FSCREENINFO, FBIOGET_VSCREENINFO, FB_FORMAT_BGR32, FB_INFO_SIZE, FB_MODE_SIZE,
    RKIO_FB_FLUSH, RKIO_FB_INFO, RKIO_FB_MODE_GET, RKIO_FB_MODE_SET,
};
use rkos_linux_abi::poll::{POLLIN, POLLOUT};
use rkos_linux_abi::traits::{Clock, File, FileStat};
use rkos_linux_abi::{
    Console, Errno, FileTable, MmapInfo, ProcessApi, SyscallArgs, SyscallResult, UserMemory,
    UserPtr,
};
use rkos_syscalls::{dispatch, SyscallCtx, HEAP_BASE, USER_MMAP_BASE};

/// Base address of the mocked low user address space (buffers, strings).
pub const MEM_BASE: u64 = 0x1000_0000;
/// Size of the mocked low user address space (bytes).
pub const MEM_SIZE: usize = 64 * 1024;
/// Base of the mapped window covering the kernel's anonymous mmap area.
pub const MMAP_WINDOW_BASE: u64 = USER_MMAP_BASE;
/// Size of the mocked mmap window (bytes).
pub const MMAP_WINDOW_SIZE: usize = 1024 * 1024;
/// `getpid()` value of the mock process.
pub const PID: u32 = 42;
/// `getppid()` value of the mock process.
pub const PPID: u32 = 1;
/// Child PID returned by `MockProc::fork`.
pub const CHILD_PID: u32 = 43;
/// Clock used for `clock_gettime`/`gettimeofday`/`sysinfo`.
pub const EPOCH_MS: u64 = 1_700_000_000_123;
/// Fake physical base of mock framebuffers.
pub const FB_PHYS: u64 = 0x0000_0000_8000_0000;
/// Fake physical base of memfd storage.
pub const MEMFD_PHYS: u64 = 0x0000_0000_9000_0000;

// ---------------------------------------------------------------------------
// user memory
// ---------------------------------------------------------------------------

struct Window {
    base: u64,
    size: usize,
    data: UnsafeCell<Vec<u8>>,
}

impl Window {
    fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            size,
            data: UnsafeCell::new(vec![0u8; size]),
        }
    }

    fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.base.saturating_add(self.size as u64)
    }

    fn offset(&self, addr: u64, len: usize) -> Result<(usize, usize), Errno> {
        let start = addr.checked_sub(self.base).ok_or(Errno::Fault)? as usize;
        let end = start.checked_add(len).ok_or(Errno::Fault)?;
        if end > self.size {
            return Err(Errno::Fault);
        }
        Ok((start, end))
    }

    fn raw(&self) -> &[u8] {
        // SAFETY: test mocks are single-threaded and never mutate while a
        // borrowed slice is alive.
        unsafe { &*self.data.get() }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut [u8]) -> R) -> R {
        // SAFETY: see `raw`.
        let data = unsafe { &mut *self.data.get() };
        f(data)
    }
}

/// Two-window user memory plus a record of runner mapping calls.
pub struct MockMem {
    low: Window,
    mmap: Window,
    pub anon_maps: Vec<(u64, u64)>,
    pub phys_maps: Vec<(u64, u64, u64)>,
    pub unmaps: Vec<(u64, u64)>,
}

impl MockMem {
    fn new() -> Self {
        Self {
            low: Window::new(MEM_BASE, MEM_SIZE),
            mmap: Window::new(MMAP_WINDOW_BASE, MMAP_WINDOW_SIZE),
            anon_maps: Vec::new(),
            phys_maps: Vec::new(),
            unmaps: Vec::new(),
        }
    }

    fn window(&self, addr: u64) -> Result<&Window, Errno> {
        if self.low.contains(addr) {
            Ok(&self.low)
        } else if self.mmap.contains(addr) {
            Ok(&self.mmap)
        } else {
            Err(Errno::Fault)
        }
    }

    fn locate(&self, ptr: UserPtr, len: usize) -> Result<(&Window, usize, usize), Errno> {
        let window = self.window(ptr.0)?;
        let (start, end) = window.offset(ptr.0, len)?;
        Ok((window, start, end))
    }

    pub fn write(&self, addr: u64, bytes: &[u8]) {
        let (window, start, end) = self
            .locate(UserPtr(addr), bytes.len())
            .expect("test wrote outside mocked user memory");
        window.with_mut(|data| data[start..end].copy_from_slice(bytes));
    }

    pub fn bytes(&self, addr: u64, len: usize) -> Vec<u8> {
        let (window, start, end) = self
            .locate(UserPtr(addr), len)
            .expect("test read outside mocked user memory");
        window.raw()[start..end].to_vec()
    }
}

impl UserMemory for MockMem {
    fn copy_from_user(&self, src: UserPtr, dst: &mut [u8]) -> Result<(), Errno> {
        if dst.is_empty() {
            return Ok(());
        }
        let (window, start, end) = self.locate(src, dst.len())?;
        dst.copy_from_slice(&window.raw()[start..end]);
        Ok(())
    }

    fn copy_to_user(&self, dst: UserPtr, src: &[u8]) -> Result<(), Errno> {
        if src.is_empty() {
            return Ok(());
        }
        let (window, start, end) = self.locate(dst, src.len())?;
        window.with_mut(|data| data[start..end].copy_from_slice(src));
        Ok(())
    }

    fn copy_string_from_user(&self, src: UserPtr, max: usize) -> Result<&str, Errno> {
        let (window, start, _) = self.locate(src, 0)?;
        let available = window.size.saturating_sub(start);
        let limit = available.min(max);
        let bytes = &window.raw()[start..start + limit];
        let end = bytes.iter().position(|&b| b == 0).ok_or(Errno::Inval)?;
        std::str::from_utf8(&bytes[..end]).map_err(|_| Errno::Inval)
    }

    fn validate_read(&self, start: UserPtr, len: u64) -> Result<(), Errno> {
        let len = usize::try_from(len).map_err(|_| Errno::Fault)?;
        self.locate(start, len).map(|_| ())
    }

    fn validate_write(&self, start: UserPtr, len: u64) -> Result<(), Errno> {
        let len = usize::try_from(len).map_err(|_| Errno::Fault)?;
        self.locate(start, len).map(|_| ())
    }

    fn map_anon(&mut self, va: u64, len: u64, _prot: u64) -> Result<(), Errno> {
        self.anon_maps.push((va, len));
        Ok(())
    }

    fn map_phys(&mut self, va: u64, phys: u64, len: u64, _prot: u64) -> Result<(), Errno> {
        self.phys_maps.push((va, phys, len));
        Ok(())
    }

    fn unmap(&mut self, va: u64, len: u64) -> Result<(), Errno> {
        self.unmaps.push((va, len));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// console
// ---------------------------------------------------------------------------

pub struct MockConsole {
    pub out: Vec<u8>,
    pub input: Vec<u8>,
    pub input_pos: usize,
}

impl MockConsole {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            input: Vec::new(),
            input_pos: 0,
        }
    }
}

impl Console for MockConsole {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        let available = self.input.len().saturating_sub(self.input_pos);
        let n = available.min(buf.len());
        buf[..n].copy_from_slice(&self.input[self.input_pos..self.input_pos + n]);
        self.input_pos += n;
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }
}

// ---------------------------------------------------------------------------
// files, devices and sockets
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct MockMessage {
    pub data: Vec<u8>,
    pub fds: Vec<MockFile>,
}

#[derive(Clone, Copy, Debug)]
pub struct MockFb {
    pub width: u32,
    pub height: u32,
    pub stride_px: u32,
    pub format: u32,
    pub addr: u64,
    pub mode_width: u32,
    pub mode_height: u32,
    /// `true` for a backend that cannot switch modes (GOP).
    pub fixed_mode: bool,
}

impl Default for MockFb {
    fn default() -> Self {
        Self {
            width: 1024,
            height: 768,
            stride_px: 1024,
            format: FB_FORMAT_BGR32,
            addr: FB_PHYS,
            mode_width: 1024,
            mode_height: 768,
            fixed_mode: false,
        }
    }
}

/// In-memory file, device or socket end.
#[derive(Clone)]
pub struct MockFile {
    pub data: Vec<u8>,
    pub pos: usize,
    pub poll_events: u16,
    pub mmap: Option<MmapInfo>,
    pub inbox: VecDeque<MockMessage>,
    pub peer: Option<i32>,
    pub listening: bool,
    pub bound: Option<String>,
    pub is_fb: bool,
    pub fb: Option<MockFb>,
    pub is_memfd: bool,
    pub is_dir: bool,
    pub dir_entries: Vec<u8>,
    /// Optional maximum bytes per `read` (tests short-read loops).
    pub short: Option<usize>,
}

impl MockFile {
    fn plain(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            pos: 0,
            poll_events: POLLIN | POLLOUT,
            mmap: None,
            inbox: VecDeque::new(),
            peer: None,
            listening: false,
            bound: None,
            is_fb: false,
            fb: None,
            is_memfd: false,
            is_dir: false,
            dir_entries: Vec::new(),
            short: None,
        }
    }

    fn socket() -> Self {
        Self {
            poll_events: POLLOUT,
            ..Self::plain(b"")
        }
    }
}

impl File for MockFile {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        if self.peer.is_some() || self.listening || self.is_fb {
            return Err(Errno::Inval);
        }
        let available = self.data.len().saturating_sub(self.pos);
        let limit = self.short.unwrap_or(usize::MAX);
        let n = available.min(buf.len()).min(limit);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        if self.peer.is_some() || self.is_fb {
            return Err(Errno::Inval);
        }
        if self.pos > self.data.len() {
            self.data.resize(self.pos, 0);
        }
        let end = self.pos + buf.len();
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[self.pos..end].copy_from_slice(buf);
        self.pos = end;
        Ok(buf.len())
    }

    fn seek(&mut self, offset: i64, whence: u32) -> Result<u64, Errno> {
        let base = match whence {
            0 => 0i64,
            1 => self.pos as i64,
            2 => self.data.len() as i64,
            _ => return Err(Errno::Inval),
        };
        let target = base.checked_add(offset).ok_or(Errno::Inval)?;
        if target < 0 {
            return Err(Errno::Inval);
        }
        self.pos = target as usize;
        Ok(self.pos as u64)
    }

    fn stat(&self) -> FileStat {
        let (mode, nlink) = if self.is_dir {
            (0o040_755, 2)
        } else {
            (0o100_644, 1)
        };
        FileStat {
            size: self.data.len() as u64,
            mode,
            ino: 1,
            nlink,
            is_dir: self.is_dir,
        }
    }

    fn poll(&mut self, events: u16) -> Result<u16, Errno> {
        let mut ready = self.poll_events & events;
        if self.peer.is_some() {
            if !self.inbox.is_empty() {
                ready |= events & POLLIN;
            } else {
                ready &= !(events & POLLIN);
            }
        }
        Ok(ready)
    }

    fn mmap_info(&self) -> Option<MmapInfo> {
        self.mmap
    }
}

pub struct MockFiles {
    pub slots: Vec<Option<MockFile>>,
    pub opened: Vec<String>,
    pub bindings: HashMap<String, i32>,
    pub pending: HashMap<String, Vec<i32>>,
    pub last_sent_fds: Vec<i32>,
    /// Descriptors passed to `fsync`/`fdatasync`.
    pub fsynced: Vec<i32>,
    /// `(path, mode)` pairs passed to `mkdirat`.
    pub mkdirs: Vec<(String, u32)>,
}

impl MockFiles {
    fn new() -> Self {
        Self {
            slots: vec![None, None, None],
            opened: Vec::new(),
            bindings: HashMap::new(),
            pending: HashMap::new(),
            last_sent_fds: Vec::new(),
            fsynced: Vec::new(),
            mkdirs: Vec::new(),
        }
    }

    fn allocate(&mut self, file: MockFile) -> Result<i32, Errno> {
        for index in 3..self.slots.len() {
            if self.slots[index].is_none() {
                self.slots[index] = Some(file);
                return Ok(index as i32);
            }
        }
        self.slots.push(Some(file));
        Ok((self.slots.len() - 1) as i32)
    }

    pub fn add_file(&mut self, data: &[u8]) -> i32 {
        self.allocate(MockFile::plain(data)).unwrap()
    }

    pub fn add_short_file(&mut self, data: &[u8], per_read: usize) -> i32 {
        let mut file = MockFile::plain(data);
        file.short = Some(per_read);
        self.allocate(file).unwrap()
    }

    pub fn add_fb(&mut self, fb: MockFb) -> i32 {
        let mut file = MockFile::plain(b"");
        file.is_fb = true;
        file.fb = Some(fb);
        file.mmap = Some(MmapInfo {
            phys: fb.addr,
            len: (fb.stride_px as u64) * (fb.height as u64) * 4,
        });
        self.allocate(file).unwrap()
    }

    pub fn add_dir(&mut self, entries: &[u8]) -> i32 {
        let mut file = MockFile::plain(b"");
        file.is_dir = true;
        file.dir_entries = entries.to_vec();
        self.allocate(file).unwrap()
    }

    pub fn add_memfd(&mut self, size: u64) -> i32 {
        let fd = self.add_file(b"");
        if let Some(file) = self
            .slots
            .get_mut(fd as usize)
            .and_then(|slot| slot.as_mut())
        {
            file.is_memfd = true;
            file.mmap = Some(MmapInfo {
                phys: MEMFD_PHYS + fd as u64 * 0x10_0000,
                len: 0,
            });
            file.data.resize(size as usize, 0);
            if let Some(info) = file.mmap.as_mut() {
                info.len = size;
            }
        }
        fd
    }

    pub fn file(&self, fd: i32) -> &MockFile {
        self.slots
            .get(fd as usize)
            .and_then(|slot| slot.as_ref())
            .unwrap_or_else(|| panic!("fd {fd} is not an open mock file"))
    }

    fn file_mut(&mut self, fd: i32) -> Result<&mut MockFile, Errno> {
        self.slots
            .get_mut(fd as usize)
            .and_then(|slot| slot.as_mut())
            .ok_or(Errno::BadF)
    }

    fn clone_file(&self, fd: i32) -> Result<MockFile, Errno> {
        self.slots
            .get(fd as usize)
            .and_then(|slot| slot.as_ref())
            .cloned()
            .ok_or(Errno::BadF)
    }
}

impl FileTable for MockFiles {
    fn open(&mut self, path: &str, _flags: u32, _mode: u32) -> Result<i32, Errno> {
        self.opened.push(path.to_string());
        self.allocate(MockFile::plain(b""))
    }

    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), Errno> {
        self.mkdirs.push((path.to_string(), mode));
        Ok(())
    }

    fn close(&mut self, fd: i32) -> Result<(), Errno> {
        let slot = self.slots.get_mut(fd as usize).ok_or(Errno::BadF)?;
        if slot.take().is_none() {
            return Err(Errno::BadF);
        }
        Ok(())
    }

    fn fsync(&mut self, fd: i32) -> Result<(), Errno> {
        self.file_mut(fd)?;
        self.fsynced.push(fd);
        Ok(())
    }

    fn fd(&mut self, fd: i32) -> Result<&mut dyn File, Errno> {
        let slot = self.slots.get_mut(fd as usize).ok_or(Errno::BadF)?;
        match slot {
            Some(file) => Ok(file as &mut dyn File),
            None => Err(Errno::BadF),
        }
    }

    fn dup(&mut self, fd: i32) -> Result<i32, Errno> {
        let clone = self.clone_file(fd)?;
        self.allocate(clone)
    }

    fn dup2(&mut self, old: i32, new: i32) -> Result<i32, Errno> {
        if old < 0 || new < 0 {
            return Err(Errno::BadF);
        }
        let clone = self.clone_file(old)?;
        let index = new as usize;
        if index >= self.slots.len() {
            self.slots.resize(index + 1, None);
        }
        self.slots[index] = Some(clone);
        Ok(new)
    }

    fn readdir(&mut self, fd: i32, out: &mut [u8]) -> Result<usize, Errno> {
        let file = self.file_mut(fd)?;
        if !file.is_dir {
            return Err(Errno::NotTy);
        }
        let count = out.len().min(file.dir_entries.len());
        out[..count].copy_from_slice(&file.dir_entries[..count]);
        file.dir_entries.drain(..count);
        Ok(count)
    }

    fn mmap(&mut self, fd: i32, offset: u64) -> Result<MmapInfo, Errno> {
        let file = self.file_mut(fd)?;
        let info = file.mmap.ok_or(Errno::NotSupp)?;
        if offset > info.len {
            return Err(Errno::Inval);
        }
        Ok(info)
    }

    fn ioctl(&mut self, fd: i32, request: u64, arg: u64) -> Result<u64, Errno> {
        let file = self.file_mut(fd)?;
        if !file.is_fb {
            return Err(Errno::NotTy);
        }
        let fb = file.fb.ok_or(Errno::NotTy)?;
        match request {
            RKIO_FB_INFO => {
                if arg == 0 {
                    return Err(Errno::Fault);
                }
                let mut raw = [0u8; FB_INFO_SIZE];
                raw[0..4].copy_from_slice(&fb.width.to_le_bytes());
                raw[4..8].copy_from_slice(&fb.height.to_le_bytes());
                raw[8..12].copy_from_slice(&fb.stride_px.to_le_bytes());
                raw[12..16].copy_from_slice(&fb.format.to_le_bytes());
                raw[16..24].copy_from_slice(&fb.addr.to_le_bytes());
                // SAFETY: the syscall layer passes a live kernel buffer of
                // exactly FB_INFO_SIZE bytes (its stack).
                unsafe {
                    std::ptr::copy_nonoverlapping(raw.as_ptr(), arg as *mut u8, FB_INFO_SIZE);
                }
                Ok(0)
            }
            RKIO_FB_MODE_GET => {
                if arg == 0 {
                    return Err(Errno::Fault);
                }
                let mut raw = [0u8; FB_MODE_SIZE];
                raw[0..4].copy_from_slice(&fb.mode_width.to_le_bytes());
                raw[4..8].copy_from_slice(&fb.mode_height.to_le_bytes());
                // SAFETY: see FBIOGETINFO.
                unsafe {
                    std::ptr::copy_nonoverlapping(raw.as_ptr(), arg as *mut u8, FB_MODE_SIZE);
                }
                Ok(0)
            }
            RKIO_FB_MODE_SET => {
                if arg == 0 {
                    return Err(Errno::Fault);
                }
                if fb.fixed_mode {
                    return Err(Errno::NotSupp);
                }
                let mut raw = [0u8; FB_MODE_SIZE];
                // SAFETY: the syscall layer copied the user's FbMode into a
                // live kernel buffer before calling.
                unsafe {
                    std::ptr::copy_nonoverlapping(arg as *const u8, raw.as_mut_ptr(), FB_MODE_SIZE);
                }
                let width = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                let height = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
                if width == 0 || height == 0 || width > 8192 || height > 8192 {
                    return Err(Errno::Inval);
                }
                if let Some(stored) = file.fb.as_mut() {
                    stored.mode_width = width;
                    stored.mode_height = height;
                }
                Ok(0)
            }
            RKIO_FB_FLUSH => Ok(0),
            FBIOGET_VSCREENINFO => {
                if arg == 0 {
                    return Err(Errno::Fault);
                }
                let mut raw = [0u8; 160];
                raw[0..4].copy_from_slice(&fb.width.to_le_bytes());
                raw[4..8].copy_from_slice(&fb.height.to_le_bytes());
                raw[8..12].copy_from_slice(&fb.width.to_le_bytes());
                raw[12..16].copy_from_slice(&fb.height.to_le_bytes());
                raw[24..28].copy_from_slice(&32u32.to_le_bytes()); // bpp
                                                                   // red/green/blue bitfields (offset/length/msb_right)
                raw[32..36].copy_from_slice(&16u32.to_le_bytes());
                raw[36..40].copy_from_slice(&8u32.to_le_bytes());
                raw[44..48].copy_from_slice(&8u32.to_le_bytes());
                raw[48..52].copy_from_slice(&8u32.to_le_bytes());
                raw[56..60].copy_from_slice(&0u32.to_le_bytes());
                raw[60..64].copy_from_slice(&8u32.to_le_bytes());
                // SAFETY: see FBIOGETINFO.
                unsafe {
                    std::ptr::copy_nonoverlapping(raw.as_ptr(), arg as *mut u8, 160);
                }
                Ok(0)
            }
            FBIOGET_FSCREENINFO => {
                if arg == 0 {
                    return Err(Errno::Fault);
                }
                let mut raw = [0u8; 80];
                raw[..9].copy_from_slice(b"rkos-mock");
                let bytes = (fb.stride_px as u64) * (fb.height as u64) * 4;
                raw[16..24].copy_from_slice(&fb.addr.to_le_bytes());
                raw[24..28].copy_from_slice(&(bytes as u32).to_le_bytes());
                raw[48..52].copy_from_slice(&(fb.stride_px * 4).to_le_bytes());
                // SAFETY: see FBIOGETINFO.
                unsafe {
                    std::ptr::copy_nonoverlapping(raw.as_ptr(), arg as *mut u8, 80);
                }
                Ok(0)
            }
            _ => Err(Errno::NotTy),
        }
    }

    fn pipe(&mut self) -> Result<(i32, i32), Errno> {
        let read_fd = self.allocate(MockFile::plain(b""))?;
        let write_fd = self.allocate(MockFile::plain(b""))?;
        Ok((read_fd, write_fd))
    }

    fn memfd_create(&mut self, _name: &str, _flags: u32) -> Result<i32, Errno> {
        let mut file = MockFile::plain(b"");
        file.is_memfd = true;
        file.mmap = Some(MmapInfo {
            phys: MEMFD_PHYS,
            len: 0,
        });
        self.allocate(file)
    }

    fn ftruncate(&mut self, fd: i32, len: u64) -> Result<(), Errno> {
        let length = usize::try_from(len).map_err(|_| Errno::Inval)?;
        let file = self.file_mut(fd)?;
        file.data.resize(length, 0);
        if let Some(info) = file.mmap.as_mut() {
            info.len = len;
        }
        Ok(())
    }

    fn socket(&mut self, _domain: i32, _type: i32, _protocol: i32) -> Result<i32, Errno> {
        self.allocate(MockFile::socket())
    }

    fn socketpair(
        &mut self,
        _domain: i32,
        _type: i32,
        _protocol: i32,
    ) -> Result<(i32, i32), Errno> {
        let first = self.allocate(MockFile::socket())?;
        let second = self.allocate(MockFile::socket())?;
        if let Some(file) = self
            .slots
            .get_mut(first as usize)
            .and_then(|slot| slot.as_mut())
        {
            file.peer = Some(second);
        }
        if let Some(file) = self
            .slots
            .get_mut(second as usize)
            .and_then(|slot| slot.as_mut())
        {
            file.peer = Some(first);
        }
        Ok((first, second))
    }

    fn bind(&mut self, fd: i32, path: &str) -> Result<(), Errno> {
        let file = self.file_mut(fd)?;
        file.bound = Some(path.to_string());
        self.bindings.insert(path.to_string(), fd);
        Ok(())
    }

    fn listen(&mut self, fd: i32, _backlog: i32) -> Result<(), Errno> {
        let file = self.file_mut(fd)?;
        if file.bound.is_none() {
            return Err(Errno::Inval);
        }
        file.listening = true;
        Ok(())
    }

    fn connect(&mut self, fd: i32, path: &str) -> Result<(), Errno> {
        let listener = *self.bindings.get(path).ok_or(Errno::NoEnt)?;
        if !self.file(listener).listening {
            return Err(Errno::ConnReset);
        }
        self.pending.entry(path.to_string()).or_default().push(fd);
        Ok(())
    }

    fn accept(&mut self, fd: i32, _flags: i32) -> Result<i32, Errno> {
        let path = self
            .slots
            .get(fd as usize)
            .and_then(|slot| slot.as_ref())
            .ok_or(Errno::BadF)?
            .bound
            .clone()
            .ok_or(Errno::Inval)?;
        let client = self
            .pending
            .get_mut(&path)
            .and_then(|queue| queue.pop())
            .ok_or(Errno::Again)?;
        let server = self.allocate(MockFile::socket())?;
        if let Some(file) = self
            .slots
            .get_mut(client as usize)
            .and_then(|slot| slot.as_mut())
        {
            file.peer = Some(server);
        }
        if let Some(file) = self
            .slots
            .get_mut(server as usize)
            .and_then(|slot| slot.as_mut())
        {
            file.peer = Some(client);
        }
        Ok(server)
    }

    fn sendmsg(&mut self, fd: i32, data: &[u8], fds: &[i32], _flags: u64) -> Result<usize, Errno> {
        let peer = self
            .slots
            .get(fd as usize)
            .and_then(|slot| slot.as_ref())
            .ok_or(Errno::BadF)?
            .peer
            .ok_or(Errno::NotSock)?;
        let mut carried = Vec::new();
        for value in fds {
            carried.push(self.clone_file(*value)?);
        }
        self.last_sent_fds = fds.to_vec();
        let message = MockMessage {
            data: data.to_vec(),
            fds: carried,
        };
        let target = self.file_mut(peer)?;
        target.inbox.push_back(message);
        Ok(data.len())
    }

    fn recvmsg(
        &mut self,
        fd: i32,
        data: &mut [u8],
        fds: &mut [i32],
        _flags: u64,
    ) -> Result<(usize, usize), Errno> {
        let message = {
            let file = self.file_mut(fd)?;
            file.inbox.pop_front().ok_or(Errno::Again)?
        };
        let bytes = message.data.len().min(data.len());
        data[..bytes].copy_from_slice(&message.data[..bytes]);
        let carried = message.fds.len();
        let mut installed = Vec::new();
        for file in message.fds.into_iter().take(fds.len()) {
            installed.push(self.allocate(file)?);
        }
        for (slot, value) in fds.iter_mut().zip(installed.iter()) {
            *slot = *value;
        }
        Ok((bytes, carried))
    }
}

// ---------------------------------------------------------------------------
// process / clock
// ---------------------------------------------------------------------------

pub struct MockProc {
    pub yields: u32,
    pub sleeps: Vec<u64>,
    pub exit_code: Option<i32>,
    pub exit_group_code: Option<i32>,
    pub fork_calls: Vec<(u64, u64, u64)>,
    pub exec_calls: Vec<(String, Vec<String>, Vec<String>)>,
    pub wait_calls: Vec<(i32, i32)>,
    pub wait_result: Option<(u32, i32)>,
}

impl MockProc {
    fn new() -> Self {
        Self {
            yields: 0,
            sleeps: Vec::new(),
            exit_code: None,
            exit_group_code: None,
            fork_calls: Vec::new(),
            exec_calls: Vec::new(),
            wait_calls: Vec::new(),
            wait_result: None,
        }
    }
}

impl ProcessApi for MockProc {
    fn pid(&self) -> u32 {
        PID
    }

    fn ppid(&self) -> u32 {
        PPID
    }

    fn exit(&mut self, code: i32) -> ! {
        self.exit_code = Some(code);
        panic!("mock-exit")
    }

    fn exit_group(&mut self, code: i32) -> ! {
        self.exit_group_code = Some(code);
        panic!("mock-exit-group")
    }

    fn yield_now(&mut self) {
        self.yields += 1;
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.sleeps.push(ms);
    }

    fn fork(&mut self, flags: u64, stack: u64, tls: u64) -> Result<u32, Errno> {
        self.fork_calls.push((flags, stack, tls));
        Ok(CHILD_PID)
    }

    fn execve(&mut self, path: &str, argv: &[&str], envp: &[&str]) -> Result<(), Errno> {
        self.exec_calls.push((
            path.to_string(),
            argv.iter().map(|value| value.to_string()).collect(),
            envp.iter().map(|value| value.to_string()).collect(),
        ));
        Ok(())
    }

    fn futex_wait(
        &mut self,
        _addr: u64,
        _val: u32,
        _private: bool,
        timeout_ms: Option<u64>,
    ) -> Result<(), Errno> {
        // Nobody can wake the mock: record the timeout (a missing one means
        // "wait forever", modelled as 1 ms) and report the spurious wakeup
        // that userland retries on.
        self.sleeps.push(timeout_ms.unwrap_or(1));
        Err(Errno::Again)
    }

    fn futex_wake(&mut self, _addr: u64, _max: usize, _private: bool) -> Result<usize, Errno> {
        // The wake test only checks that the syscall reaches the process API.
        Ok(0)
    }

    fn wait4(&mut self, pid: i32, options: i32) -> Result<Option<(u32, i32)>, Errno> {
        self.wait_calls.push((pid, options));
        Ok(self.wait_result)
    }
}

pub struct MockClock {
    pub monotonic_ms: u64,
    pub realtime_ms: u64,
}

impl MockClock {
    fn new() -> Self {
        Self {
            monotonic_ms: EPOCH_MS,
            realtime_ms: EPOCH_MS,
        }
    }
}

impl Clock for MockClock {
    fn monotonic_ms(&self) -> u64 {
        self.monotonic_ms
    }

    fn realtime_ms(&self) -> u64 {
        self.realtime_ms
    }
}

// ---------------------------------------------------------------------------
// harness
// ---------------------------------------------------------------------------

static QUIET_HOOK: Once = Once::new();

fn install_quiet_hook() {
    QUIET_HOOK.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let expected = info
                .payload()
                .downcast_ref::<&'static str>()
                .map(|message| message.starts_with("mock-exit"))
                .unwrap_or(false);
            if !expected {
                default(info);
            }
        }));
    });
}

pub struct Harness {
    pub mem: MockMem,
    pub files: MockFiles,
    pub console: MockConsole,
    pub proc: MockProc,
    pub clock: MockClock,
    pub brk: u64,
    pub mmap_hint: u64,
    pub epoch_ms: u64,
    next_user: u64,
}

impl Harness {
    pub fn new() -> Self {
        install_quiet_hook();
        Self {
            mem: MockMem::new(),
            files: MockFiles::new(),
            console: MockConsole::new(),
            proc: MockProc::new(),
            clock: MockClock::new(),
            brk: HEAP_BASE,
            mmap_hint: USER_MMAP_BASE,
            epoch_ms: EPOCH_MS,
            next_user: MEM_BASE + 0x1000,
        }
    }

    pub fn ctx(&mut self) -> SyscallCtx<'_> {
        let epoch_ms = self.epoch_ms;
        SyscallCtx::new(
            &mut self.mem,
            &mut self.files,
            &mut self.console,
            &mut self.proc,
            &mut self.brk,
            &mut self.mmap_hint,
            epoch_ms,
        )
        .with_clock(&self.clock)
    }

    pub fn call(&mut self, nr: u64, args: [u64; 6]) -> SyscallResult {
        let args = SyscallArgs::new(args[0], args[1], args[2], args[3], args[4], args[5]);
        let mut ctx = self.ctx();
        dispatch(&mut ctx, nr, &args)
    }

    pub fn call0(&mut self, nr: u64) -> SyscallResult {
        self.call(nr, [0; 6])
    }

    pub fn user_buf(&mut self, len: usize) -> u64 {
        let addr = self.next_user;
        let step = ((len as u64) + 15) & !15;
        self.next_user = addr + step.max(16);
        assert!(
            self.next_user <= MEM_BASE + MEM_SIZE as u64,
            "test harness ran out of mocked user memory"
        );
        addr
    }

    pub fn put(&mut self, addr: u64, bytes: &[u8]) {
        self.mem.write(addr, bytes);
    }

    pub fn put_str(&mut self, value: &str) -> u64 {
        let addr = self.user_buf(value.len() + 1);
        self.put(addr, value.as_bytes());
        self.put(addr + value.len() as u64, &[0]);
        addr
    }

    pub fn get(&self, addr: u64, len: usize) -> Vec<u8> {
        self.mem.bytes(addr, len)
    }
}

pub fn timespec(sec: i64, nsec: i64) -> [u8; 16] {
    let mut buf = [0u8; 16];
    buf[..8].copy_from_slice(&sec.to_le_bytes());
    buf[8..].copy_from_slice(&nsec.to_le_bytes());
    buf
}

pub fn read_i64(buf: &[u8], offset: usize) -> i64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buf[offset..offset + 8]);
    i64::from_le_bytes(bytes)
}

pub fn read_u64(buf: &[u8], offset: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buf[offset..offset + 8]);
    u64::from_le_bytes(bytes)
}

pub fn read_u16(buf: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buf[offset], buf[offset + 1]])
}

pub fn read_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

/// Write a `u64` array (argv/envp style) into mocked user memory.
pub fn put_u64s(h: &mut Harness, values: &[u64]) -> u64 {
    let addr = h.user_buf(values.len() * 8);
    let mut raw = vec![0u8; values.len() * 8];
    for (index, value) in values.iter().enumerate() {
        raw[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
    }
    h.put(addr, &raw);
    addr
}

/// Build a 56-byte `msghdr` for tests.
pub fn msghdr(iov: u64, iovlen: u64, control: u64, controllen: u64) -> [u8; 56] {
    let mut raw = [0u8; 56];
    raw[16..24].copy_from_slice(&iov.to_le_bytes());
    raw[24..32].copy_from_slice(&iovlen.to_le_bytes());
    raw[32..40].copy_from_slice(&control.to_le_bytes());
    raw[40..48].copy_from_slice(&controllen.to_le_bytes());
    raw
}

/// Build one 16-byte `iovec`.
pub fn iovec(base: u64, len: u64) -> [u8; 16] {
    let mut raw = [0u8; 16];
    raw[..8].copy_from_slice(&base.to_le_bytes());
    raw[8..].copy_from_slice(&len.to_le_bytes());
    raw
}

/// Build one 16-byte `cmsghdr` + fds payload.
pub fn cmsg_rights(fds: &[i32]) -> Vec<u8> {
    let mut raw = vec![0u8; 16 + fds.len() * 4];
    raw[..8].copy_from_slice(&((16 + fds.len() * 4) as u64).to_le_bytes());
    raw[8..12].copy_from_slice(&1i32.to_le_bytes()); // SOL_SOCKET
    raw[12..16].copy_from_slice(&1i32.to_le_bytes()); // SCM_RIGHTS
    for (index, fd) in fds.iter().enumerate() {
        raw[16 + index * 4..20 + index * 4].copy_from_slice(&fd.to_le_bytes());
    }
    raw
}

/// Build one 110-byte `sockaddr_un`.
pub fn sockaddr_un(path: &str) -> [u8; 110] {
    let mut raw = [0u8; 110];
    raw[..2].copy_from_slice(&1u16.to_le_bytes()); // AF_UNIX
    let bytes = path.as_bytes();
    let len = bytes.len().min(107);
    raw[2..2 + len].copy_from_slice(&bytes[..len]);
    raw
}
