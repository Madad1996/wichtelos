//! Linux-ABI syscall glue for `de.elf` (phase C).
//!
//! Resources (STRUCTURE.md §2):
//!
//! * `/dev/fb0` - `openat` + `ioctl(RKIO_FB_INFO)` + `mmap`,
//! * `/dev/input0` - `openat(O_RDONLY|O_NONBLOCK)` + `read` of 16-byte events,
//! * time - `clock_gettime(CLOCK_MONOTONIC/CLOCK_REALTIME)` + `clock_nanosleep`,
//! * settings - `openat`/`read` of `/disk/rkos/settings.conf` (fallback `/etc/...`).
//!
//! The syscall numbers are the Linux AArch64 ABI (`rkos-linux-abi`), so this
//! binary is a normal Linux-ABI userland program once Frontier/Gatekeeper have
//! wired the devices.

use core::arch::asm;
#[allow(unused_imports)]
use core::fmt::{self, Write as _};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::heap::FreeList;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use rkos_audio::{Audio, Sound};
use rkos_config::Settings;
use rkos_de_bin::input::{InputDecoder, RawEvent};
use rkos_de_bin::process::{InputEvent, Io, WallClock};
use rkos_gfx::{Framebuffer, PixelFormat};
use rkos_linux_abi::abi::NR;
use rkos_surface::wire::{Event as SurfaceEvent, Message as SurfaceMessage};

static PANIC_FB: AtomicUsize = AtomicUsize::new(0);
static PANIC_W: AtomicUsize = AtomicUsize::new(0);
static PANIC_H: AtomicUsize = AtomicUsize::new(0);

struct TextBuf<'a> {
    bytes: &'a mut [u8],
    len: usize,
}
impl fmt::Write for TextBuf<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let room = self.bytes.len() - self.len;
        let n = s.len().min(room);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}
impl TextBuf<'_> {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("?")
    }
}

/// Draw a red panic screen straight into the mapped framebuffer (no alloc).
pub fn panic_screen(file: &str, line: u32) {
    let ptr = PANIC_FB.load(Ordering::Relaxed);
    let (w, h) = (
        PANIC_W.load(Ordering::Relaxed),
        PANIC_H.load(Ordering::Relaxed),
    );
    if ptr == 0 || w == 0 || h == 0 {
        return;
    }
    let Some(mut fb) = (unsafe { Framebuffer::new(ptr as *mut u8, w, h, w, PixelFormat::Rgb32) })
    else {
        return;
    };
    fb.clear(rkos_gfx::Color::hex(0x8b0000));
    let white = rkos_gfx::Color::WHITE;
    fb.draw_text(40, 60, "DE PANIC", white);
    fb.draw_text(40, 100, file, white);
    let mut buffer = [0u8; 32];
    let mut text = TextBuf {
        bytes: &mut buffer,
        len: 0,
    };
    let _ = write!(text, "Zeile {line}");
    fb.draw_text(40, 130, text.as_str(), white);
    fb.draw_text(40, 180, "Desktop neu starten: F5", white);
}

const AT_FDCWD: i64 = -100;
const O_RDONLY: u64 = 0;
const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const O_NONBLOCK: u64 = 0o4000;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const MAP_SHARED: u64 = 1;
const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;

// rkos display ABI (RKIO, crates/abi). Linux fbdev numbers are compatibility
// only and never used by the desktop process.
use rkos_abi::{
    RkFbInfo, RkFbMode, RKFB_FORMAT_BGR32, RKFB_FORMAT_RGB32, RKIO_FB_FLUSH, RKIO_FB_INFO,
    RKIO_FB_MODE_GET, RKIO_FB_MODE_SET,
};

/// Settings precedence. The Settings app writes `/disk/rkos/settings.conf`
/// first (the writable FAT mount), so the reader must start there too; the
/// tmp overlay and the read-only default are only fallbacks.
const SETTINGS_PATHS: [&str; 3] = [
    "/disk/rkos/settings.conf",
    "/tmp/rkos/settings.conf",
    "/etc/rkos/settings.default.conf",
];
const MAX_SETTINGS_BYTES: usize = 8 * 1024;

fn read_settings_file() -> Option<String> {
    for path in SETTINGS_PATHS {
        if let Some(text) = read_file(path) {
            return Some(text);
        }
    }
    None
}

/// ramfb backing-store limit (1920x1080, 32 bpp).
const MAX_FB_BYTES: usize = 1920 * 1080 * 4;

/// Absolute range of the pointer device (`abs_range` in [`InputDecoder`]).
/// Vulcan's `/dev/input0` can later report it through `EVIOCGABS`; the
/// virtio-tablet standard range is 0..32767.

unsafe fn syscall1(nr: u64, a0: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, options(nostack));
    }
    ret
}

unsafe fn syscall3(nr: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, options(nostack));
    }
    ret
}

unsafe fn syscall4(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, in("x3") a3, options(nostack));
    }
    ret
}

unsafe fn syscall6(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, in("x3") a3, in("x4") a4, in("x5") a5, options(nostack));
    }
    ret
}

fn open(path: &str, flags: u64) -> Result<i32, &'static str> {
    let mut buffer = [0u8; 256];
    if path.len() + 1 > buffer.len() {
        return Err("path too long");
    }
    buffer[..path.len()].copy_from_slice(path.as_bytes());
    buffer[path.len()] = 0;
    let ret = unsafe {
        syscall4(
            NR::openat,
            AT_FDCWD as u64,
            buffer.as_ptr() as u64,
            flags,
            0,
        )
    };
    if ret < 0 {
        Err("open failed")
    } else {
        Ok(ret as i32)
    }
}

/// Create a directory (errors are ignored by callers; it usually exists).
fn mkdir(path: &str) {
    let mut buffer = [0u8; 256];
    if path.len() + 1 > buffer.len() {
        return;
    }
    buffer[..path.len()].copy_from_slice(path.as_bytes());
    buffer[path.len()] = 0;
    unsafe {
        syscall3(
            NR::mkdirat,
            AT_FDCWD as u64,
            buffer.as_ptr() as u64,
            0o755,
        );
    }
}

fn close(fd: i32) {
    unsafe {
        syscall1(NR::close, fd as u64);
    }
}

fn read(fd: i32, buffer: &mut [u8]) -> i64 {
    unsafe {
        syscall3(
            NR::read,
            fd as u64,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        )
    }
}

fn write(fd: i32, bytes: &[u8]) {
    unsafe {
        syscall3(
            NR::write,
            fd as u64,
            bytes.as_ptr() as u64,
            bytes.len() as u64,
        );
    }
}

fn now(clock: u64) -> Option<u64> {
    // struct timespec { i64 tv_sec; i64 tv_nsec; }
    let mut timespec = [0u8; 16];
    let ret = unsafe { syscall2(NR::clock_gettime, clock, timespec.as_mut_ptr() as u64) };
    if ret < 0 {
        return None;
    }
    let seconds = i64::from_le_bytes(timespec[0..8].try_into().ok()?);
    let nanos = i64::from_le_bytes(timespec[8..16].try_into().ok()?);
    Some(
        (seconds as u64)
            .saturating_mul(1_000)
            .saturating_add(nanos as u64 / 1_000_000),
    )
}

/// `clock_gettime` with two arguments (inline helper; keeps `syscall2` local).
unsafe fn syscall2(nr: u64, a0: u64, a1: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, options(nostack));
    }
    ret
}

fn sleep(millis: u64) {
    // clock_nanosleep(CLOCK_MONOTONIC, 0, &timespec, NULL)
    let mut timespec = [0u8; 16];
    let seconds = millis / 1_000;
    let nanos = (millis % 1_000) * 1_000_000;
    timespec[..8].copy_from_slice(&(seconds as i64).to_le_bytes());
    timespec[8..].copy_from_slice(&(nanos as i64).to_le_bytes());
    unsafe {
        syscall4(
            NR::clock_nanosleep,
            CLOCK_MONOTONIC,
            0,
            timespec.as_ptr() as u64,
            0,
        );
    }
}

fn read_file(path: &str) -> Option<String> {
    let fd = open(path, O_RDONLY).ok()?;
    let mut bytes = [0u8; MAX_SETTINGS_BYTES];
    let mut read_total = 0usize;
    loop {
        let n = read(fd, &mut bytes[read_total..]);
        if n <= 0 {
            break;
        }
        read_total += n as usize;
        if read_total == MAX_SETTINGS_BYTES {
            break;
        }
    }
    close(fd);
    core::str::from_utf8(&bytes[..read_total])
        .ok()
        .map(|text| text.into())
}

/// All OS resources of the desktop process.
/// Optional `/dev/snd` output; silently absent until the kernel exposes it.
struct AudioOut {
    fd: i32,
    mixer: Audio,
    last_tick_ms: u64,
}

impl AudioOut {
    fn open() -> Option<Self> {
        let fd = open("/dev/snd", O_WRONLY | O_NONBLOCK).ok()?;
        Some(Self {
            fd,
            mixer: Audio::new(),
            last_tick_ms: 0,
        })
    }

    fn play(&mut self, sound: Sound) {
        let _ = self.mixer.play(sound);
    }

    fn set_volume(&mut self, volume: u8) {
        self.mixer
            .set_volume((volume.min(100) as u16 * 255 / 100) as u8);
    }

    fn tick(&mut self, now_ms: u64) {
        if !self.mixer.active() || now_ms.saturating_sub(self.last_tick_ms) < 20 {
            return;
        }
        self.last_tick_ms = now_ms;
        let mut samples = [0i16; 960 * 2];
        self.mixer.mix_into(&mut samples);
        let bytes = unsafe {
            core::slice::from_raw_parts(samples.as_ptr() as *const u8, samples.len() * 2)
        };
        write(self.fd, bytes);
    }
}

pub struct SysIo {
    framebuffer: Framebuffer,
    fb_fd: i32,
    input: i32,
    decoder: InputDecoder,
    input_pending: [u8; RawEvent::SIZE],
    input_filled: usize,
    children: Vec<i32>,
    server: Option<crate::socket::Server>,
    clients: Vec<(u32, crate::socket::Client)>,
    next_client: u32,
    eof_queue: Vec<u32>,
    spawned_paths: Vec<String>,
    server_error: Option<&'static str>,
    last_settings: Option<String>,
    last_send_log_ms: u64,
    audio: Option<AudioOut>,
}

impl SysIo {
    /// Open `/dev/fb0` + `/dev/input0` and load the settings.
    pub fn open() -> Result<(Self, Settings), &'static str> {
        let fb_fd = open("/dev/fb0", O_RDWR).map_err(|_| "/dev/fb0: open failed")?;
        let mut info_bytes = [0u8; 256];
        let ret = unsafe {
            syscall3(
                NR::ioctl,
                fb_fd as u64,
                RKIO_FB_INFO as u64,
                info_bytes.as_mut_ptr() as u64,
            )
        };
        if ret < 0 {
            close(fb_fd);
            return Err("/dev/fb0: RKIO_FB_INFO failed");
        }
        let info = unsafe { core::ptr::read_unaligned(info_bytes.as_ptr() as *const RkFbInfo) };
        if info.width == 0 || info.height == 0 || info.stride_px < info.width || info.stride_px == 0
        {
            close(fb_fd);
            return Err("/dev/fb0: invalid geometry");
        }
        // Read the mode separately as well: the DE's policy path uses
        // FBIOGETMODE/FBIOSETMODE, and a mismatch with FBIOGETINFO would mean
        // the service state is inconsistent.
        let mut mode_bytes = [0u8; 256];
        let ret = unsafe {
            syscall3(
                NR::ioctl,
                fb_fd as u64,
                RKIO_FB_MODE_GET as u64,
                mode_bytes.as_mut_ptr() as u64,
            )
        };
        if ret < 0 {
            close(fb_fd);
            return Err("/dev/fb0: FBIOGETMODE failed");
        }
        let mode = unsafe { core::ptr::read_unaligned(mode_bytes.as_ptr() as *const RkFbMode) };
        if mode.width != info.width || mode.height != info.height {
            close(fb_fd);
            return Err("/dev/fb0: FBIOGETMODE/FBIOGETINFO mismatch");
        }
        let format = match info.format {
            RKFB_FORMAT_RGB32 => PixelFormat::Rgb32,
            RKFB_FORMAT_BGR32 => PixelFormat::Bgr32,
            _ => {
                close(fb_fd);
                return Err("/dev/fb0: unsupported pixel format");
            }
        };
        let length = info.stride_px as usize * info.height as usize * 4;
        let mapped = unsafe {
            syscall6(
                NR::mmap,
                0,
                length as u64,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                fb_fd as u64,
                0,
            )
        };
        if mapped < 0 {
            close(fb_fd);
            return Err("/dev/fb0: mmap failed");
        }
        PANIC_FB.store(mapped as usize, Ordering::Relaxed);
        PANIC_W.store(info.width as usize, Ordering::Relaxed);
        PANIC_H.store(info.height as usize, Ordering::Relaxed);
        let Some(framebuffer) = (unsafe {
            Framebuffer::new(
                mapped as *mut u8,
                info.width as usize,
                info.height as usize,
                info.stride_px as usize,
                format,
            )
        }) else {
            close(fb_fd);
            return Err("/dev/fb0: invalid framebuffer geometry");
        };

        let input =
            open("/dev/input0", O_RDONLY | O_NONBLOCK).map_err(|_| "/dev/input0: open failed")?;
        let settings_text = read_settings_file();
        let settings = settings_text
            .as_deref()
            .map(rkos_config::parse)
            .unwrap_or_default();
        let (server, server_error) = match crate::socket::Server::bind() {
            Ok(server) => {
                rkos_log::logln!("de: surface server ready (/run/de.sock)");
                (Some(server), None)
            }
            Err(error) => {
                rkos_log::logln!("de: surface server unavailable ({error})");
                (None, Some(error))
            }
        };
        let mut io = Self {
            framebuffer,
            fb_fd,
            input,
            decoder: InputDecoder::new((info.width as i32, info.height as i32)),
            input_pending: [0u8; RawEvent::SIZE],
            input_filled: 0,
            children: Vec::new(),
            server,
            clients: Vec::new(),
            next_client: 1,
            eof_queue: Vec::new(),
            spawned_paths: Vec::new(),
            server_error,
            last_settings: settings_text,
            last_send_log_ms: 0,
            audio: AudioOut::open(),
        };
        // The configured resolution is applied before the first frame, so the
        // desktop does not flash at the boot mode when the settings differ.
        let wanted = (
            settings.display_width as u32,
            settings.display_height as u32,
        );
        if wanted != (info.width, info.height) {
            if let Err(error) = io.set_display_mode(wanted.0, wanted.1) {
                rkos_log::logln!(
                    "display: initial {}x{} not applied: {}",
                    wanted.0,
                    wanted.1,
                    error
                );
            }
        }
        Ok((io, settings))
    }

    /// Switch `/dev/fb0` to `width`x`height` through the native RKIO ABI,
    /// re-map the new surface and rebuild the `Framebuffer` view.
    ///
    /// The kernel service unmaps the old user mapping on success; this side
    /// maps the new length (`stride_px * 4 * height`) and replaces the view.
    /// GOP/unsupported sources return `ENOTSUP`; the old mode stays active.
    pub fn set_display_mode(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<(u32, u32), &'static str> {
        if width == 0 || height == 0 {
            return Err("invalid display mode");
        }
        let mut mode = RkFbMode { width, height };
        let ret = unsafe {
            syscall3(
                NR::ioctl,
                self.fb_fd as u64,
                RKIO_FB_MODE_SET as u64,
                &mut mode as *mut RkFbMode as u64,
            )
        };
        if ret < 0 {
            if ret == -(rkos_abi::errno::ENOTSUP as i64) {
                rkos_log::logln!(
                    "display: GOP {}x{} (fest)",
                    self.framebuffer.width(),
                    self.framebuffer.height()
                );
                return Err("display is fixed (GOP)");
            }
            return Err("FBIOSETMODE failed");
        }

        // The kernel updated FbInfo; read the new geometry and map the new
        // surface. The old mapping was unmapped by the kernel on success.
        let mut info_bytes = [0u8; 256];
        let ret = unsafe {
            syscall3(
                NR::ioctl,
                self.fb_fd as u64,
                RKIO_FB_INFO as u64,
                info_bytes.as_mut_ptr() as u64,
            )
        };
        if ret < 0 {
            return Err("FBIOGETINFO after FBIOSETMODE failed");
        }
        let info = unsafe { core::ptr::read_unaligned(info_bytes.as_ptr() as *const RkFbInfo) };
        let length = info.size_bytes();
        if length == 0 || length > MAX_FB_BYTES {
            return Err("display surface exceeds the 8 MiB mapping limit");
        }
        let format = match info.format {
            RKFB_FORMAT_RGB32 => PixelFormat::Rgb32,
            RKFB_FORMAT_BGR32 => PixelFormat::Bgr32,
            _ => return Err("unsupported pixel format after FBIOSETMODE"),
        };
        let mapped = unsafe {
            syscall6(
                NR::mmap,
                0,
                length as u64,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                self.fb_fd as u64,
                0,
            )
        };
        if mapped < 0 {
            return Err("/dev/fb0: re-mmap after FBIOSETMODE failed");
        }
        PANIC_FB.store(mapped as usize, Ordering::Relaxed);
        PANIC_W.store(info.width as usize, Ordering::Relaxed);
        PANIC_H.store(info.height as usize, Ordering::Relaxed);
        let Some(framebuffer) = (unsafe {
            Framebuffer::new(
                mapped as *mut u8,
                info.width as usize,
                info.height as usize,
                info.stride_px as usize,
                format,
            )
        }) else {
            return Err("/dev/fb0: invalid geometry after FBIOSETMODE");
        };
        // Keep the pointer scaling in sync with the new surface.
        self.decoder = InputDecoder::new((info.width as i32, info.height as i32));
        self.framebuffer = framebuffer;
        rkos_log::logln!(
            "display: ramfb {}x{} (neu gesetzt)",
            info.width,
            info.height
        );
        Ok((info.width, info.height))
    }
}

impl Io for SysIo {
    fn framebuffer(&mut self) -> &mut Framebuffer {
        &mut self.framebuffer
    }

    fn write_settings(&mut self, text: &str) -> bool {
        // Persistent data disk first, then the writable overlays. `/disk`
        // survives a reboot; `/tmp` and the `/etc` overlay do not.
        const TARGETS: [(&str, &str); 3] = [
            ("/disk/rkos/settings.conf", "/disk/rkos"),
            ("/tmp/rkos/settings.conf", "/tmp/rkos"),
            ("/etc/rkos/settings.conf", "/etc/rkos"),
        ];
        for (path, dir) in TARGETS {
            mkdir(dir);
            if let Ok(fd) = open(path, O_WRONLY | O_CREAT | O_TRUNC) {
                write(fd, text.as_bytes());
                close(fd);
                return true;
            }
        }
        false
    }

    fn poll_event(&mut self) -> Option<InputEvent> {
        loop {
            if self.input_filled == RawEvent::SIZE {
                self.input_filled = 0;
                let event = RawEvent::from_bytes(&self.input_pending);
                if let Some(decoded) = self.decoder.feed(event) {
                    return Some(decoded);
                }
                continue;
            }
            let mut scratch = [0u8; RawEvent::SIZE];
            let want = RawEvent::SIZE - self.input_filled;
            let n = read(self.input, &mut scratch[..want]);
            if n <= 0 {
                return None;
            }
            let n = n as usize;
            self.input_pending[self.input_filled..self.input_filled + n]
                .copy_from_slice(&scratch[..n]);
            self.input_filled += n;
        }
    }

    fn now_ms(&mut self) -> u64 {
        now(CLOCK_MONOTONIC).unwrap_or(0)
    }

    fn wall_clock(&mut self) -> Option<WallClock> {
        now(CLOCK_REALTIME).map(|millis| WallClock {
            unix_seconds: millis / 1_000,
        })
    }

    fn settings(&mut self) -> Option<Settings> {
        let text = read_settings_file();
        let text = text?;
        if self.last_settings.as_deref() == Some(text.as_str()) {
            return None;
        }
        self.last_settings = Some(text.clone());
        let settings = rkos_config::parse(&text);
        // Live display mode changes are driven by the settings file; the
        // desktop process owns the policy, this glue only performs the ioctl.
        let wanted = (
            settings.display_width as u32,
            settings.display_height as u32,
        );
        if wanted
            != (
                self.framebuffer.width() as u32,
                self.framebuffer.height() as u32,
            )
        {
            if let Err(error) = self.set_display_mode(wanted.0, wanted.1) {
                rkos_log::logln!(
                    "display: settings {}x{} not applied: {}",
                    wanted.0,
                    wanted.1,
                    error
                );
            }
        }
        Some(settings)
    }

    fn present(&mut self) {
        // Cached non-ramfb backends need a flush; ramfb ignores it.
        unsafe {
            syscall3(NR::ioctl, self.fb_fd as u64, RKIO_FB_FLUSH as u64, 0);
        }
    }

    fn wait(&mut self, millis: u64) {
        sleep(millis);
    }

    fn play_sound(&mut self, sound: Sound) {
        if let Some(audio) = self.audio.as_mut() {
            audio.play(sound);
        }
    }

    fn set_volume(&mut self, volume: u8) {
        if let Some(audio) = self.audio.as_mut() {
            audio.set_volume(volume);
        }
    }

    fn audio_tick(&mut self, now_ms: u64) {
        if let Some(audio) = self.audio.as_mut() {
            audio.tick(now_ms);
        }
    }

    fn spawn_app(&mut self, path: &str) -> bool {
        if self.spawned_paths.iter().any(|spawned| spawned == path) {
            rkos_log::logln!("de: {path} already running, not spawning again");
            return true;
        }
        let mut path_buf = [0u8; 256];
        if path.len() + 1 > path_buf.len() {
            return false;
        }
        path_buf[..path.len()].copy_from_slice(path.as_bytes());
        let argv = [path_buf.as_ptr(), core::ptr::null()];
        let envp = [b"PATH=/apps\0".as_ptr(), core::ptr::null()];
        // clone(SIGCHLD); the child has no return path.
        let ret = unsafe {
            syscall6(
                NR::clone,
                17, // SIGCHLD
                0,
                0,
                0,
                0,
                0,
            )
        };
        if ret < 0 {
            rkos_log::logln!("de: clone failed for {path}");
            return false;
        }
        if ret == 0 {
            let error = unsafe {
                syscall3(
                    NR::execve,
                    path_buf.as_ptr() as u64,
                    argv.as_ptr() as u64,
                    envp.as_ptr() as u64,
                )
            };
            // Negative return = -errno (ENOENT, ENOEXEC, EACCES, ...).
            rkos_log::logln!("de: exec {path} failed: {}", -error);
            exit(127);
        }
        self.children.push(ret as i32);
        self.spawned_paths.push(String::from(path));
        rkos_log::logln!("de: started {path} (pid {})", ret);
        true
    }

    fn surface_event(&mut self) -> Option<(u32, SurfaceMessage, Option<i32>)> {
        if let Some(server) = self.server.as_mut() {
            while let Some(client) = server.accept() {
                let id = self.next_client;
                self.next_client = self.next_client.wrapping_add(1).max(1);
                rkos_log::logln!("de: surface client connected (client {id})");
                self.clients.push((id, client));
            }
        }
        for (id, client) in self.clients.iter_mut() {
            if client.is_closed() {
                self.eof_queue.push(*id);
                continue;
            }
            let mut buffer = [0u8; 512];
            let mut length = 0usize;
            let mut received_fd: Option<i32> = None;
            if let Some((bytes, fd)) = client.recv() {
                length = bytes.len().min(buffer.len());
                buffer[..length].copy_from_slice(&bytes[..length]);
                received_fd = fd;
            }
            if client.is_closed() {
                self.eof_queue.push(*id);
                continue;
            }
            if length > 0 {
                match rkos_surface::wire::decode_message(&buffer[..length]) {
                    Ok(message) => {
                        return Some((*id, globalize_message(*id, message), received_fd))
                    }
                    Err(error) => rkos_log::logln!("de: bad surface message ({error:?})"),
                }
            }
        }
        if let Some(id) = self.eof_queue.first().copied() {
            // Drop the socket now; keep the id queued so `surface_eof` can
            // report it to the process loop and close the windows.
            self.clients.retain(|(client, _)| *client != id);
        }
        None
    }

    fn surface_send(&mut self, id: u32, event: SurfaceEvent) -> bool {
        // `Welcome` goes to the connection id; every other event carries the
        // *global* surface id `<client> * 1000 + wire`. Clients only know
        // their local wire id, so translate before encoding.
        let is_welcome = matches!(event, SurfaceEvent::Welcome { .. });
        let (client_id, wire_id) = if !is_welcome && id >= 1000 {
            rkos_de_bin::surface_server::client_and_wire(id)
        } else {
            (id, id)
        };
        let localize = !is_welcome;
        let event = if localize {
            rkos_de_bin::surface_server::localize_event(wire_id, event)
        } else {
            event
        };
        let ok = self
            .clients
            .iter_mut()
            .find(|(client, _)| *client == client_id)
            .map(|(_, client)| client.send_event(&event))
            .unwrap_or(false);
        // Rate-limited send result for the keyboard path: makes a broken
        // client-id mapping visible without spamming the UART.
        let now = self.now_ms();
        if localize
            && matches!(event, SurfaceEvent::Key { .. })
            && now.saturating_sub(self.last_send_log_ms) >= 100
        {
            self.last_send_log_ms = now;
            rkos_log::logln!(
                "de: key send client={client_id} wire={wire_id} ok={ok} (global={id})"
            );
        }
        ok
    }

    fn map_shm(&mut self, fd: i32, stride_px: u32, height: u32) -> Option<Arc<Vec<u32>>> {
        let Some(length) = (stride_px as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            return None;
        };
        if length == 0 || length > 64 << 20 {
            rkos_log::logln!("de: attach length rejected len={length}");
            return None;
        }
        // mmap expects a page-multiple length on rkos.
        let length = (length + 4095) & !4095;
        let mapped = unsafe {
            syscall6(
                NR::mmap,
                0,
                length as u64,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                fd as u64,
                0,
            )
        };
        if mapped < 0 {
            rkos_log::logln!("de: attach mmap failed errno={} len={}", -mapped, length);
            return None;
        }
        // Zero-copy: the DE reads the client's memfd directly. The bump
        // allocator never frees, so copying a full 3 MiB surface per attach
        // exhausted the 8 MiB heap. The mapping stays alive as the surface
        // window's pixels; `Vec`'s dealloc is a no-op in this allocator.
        let pixels = unsafe { Vec::from_raw_parts(mapped as *mut u32, length / 4, length / 4) };
        Some(Arc::new(pixels))
    }

    fn process_alive(&mut self, pid: u32) -> bool {
        // `kill(pid, 0)`: 0 = alive, -ESRCH = gone.
        let ret = unsafe { syscall3(NR::kill, pid as u64, 0, 0) };
        ret == 0
    }

    fn drop_surface_client(&mut self, id: u32) {
        if let Some(index) = self.clients.iter().position(|(client, _)| *client == id) {
            // `Client::drop` closes the accepted fd.
            self.clients.remove(index);
        }
        self.eof_queue.retain(|queued| *queued != id);
    }

    fn surface_server_error(&self) -> Option<&'static str> {
        self.server_error
    }

    fn heap_used(&mut self) -> Option<(usize, usize)> {
        Some((ALLOC.used(), ALLOC.capacity()))
    }

    fn surface_eof(&mut self) -> Option<u32> {
        self.eof_queue.pop()
    }

    fn child_count(&mut self) -> usize {
        // `kill(pid, 0)` is the cheapest liveness probe; the list is short and
        // this only runs for the overlay's once-per-second refresh.
        self.children
            .iter()
            .filter(|pid| unsafe { syscall3(NR::kill, **pid as u64, 0, 0) } == 0)
            .count()
    }

    fn is_child(&self, pid: u32) -> bool {
        self.children.iter().any(|child| *child == pid as i32)
    }

    fn request_restart(&mut self) -> bool {
        // Linux `reboot(2)` argument order; only the command in a2 is
        // evaluated by the kernel (single-user OS). rkos uses a private
        // command for the userland soft restart, never PSCI.
        const LINUX_REBOOT_MAGIC1: u64 = 0xfee1dead;
        const LINUX_REBOOT_MAGIC2: u64 = 672274793;
        let ret = unsafe {
            syscall4(
                NR::reboot,
                LINUX_REBOOT_MAGIC1,
                LINUX_REBOOT_MAGIC2,
                rkos_abi::RK_REBOOT_CMD_USERLAND_RESTART,
                0,
            )
        };
        if ret < 0 {
            rkos_log::logln!("de: restart syscall failed errno={}", -ret);
            false
        } else {
            true
        }
    }

    fn reap_children(&mut self) -> Vec<(i32, i32)> {
        let mut reaped: Vec<(i32, i32)> = Vec::new();
        loop {
            let mut status: i32 = 0;
            let pid = unsafe {
                syscall4(
                    NR::wait4,
                    u64::MAX, // -1: any child
                    &mut status as *mut i32 as u64,
                    1, // WNOHANG
                    0,
                )
            };
            if pid <= 0 {
                break;
            }
            let pid = pid as i32;
            rkos_log::logln!("de: child {pid} exited status=0x{:x}", status as u32);
            if let Some(index) = self.children.iter().position(|child| *child == pid) {
                self.children.remove(index);
            }
            reaped.push((pid, status));
        }
        reaped
    }

    fn read_file_bytes(&mut self, path: &str, max: usize) -> Option<Vec<u8>> {
        let fd = open(path, O_RDONLY).ok()?;
        let mut bytes: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let n = read(fd, &mut chunk);
            if n <= 0 {
                break;
            }
            let n = n as usize;
            if bytes.len().saturating_add(n) > max {
                rkos_log::logln!("de: {path}: file exceeds {max} bytes");
                close(fd);
                return None;
            }
            bytes.extend_from_slice(&chunk[..n]);
        }
        close(fd);
        if bytes.is_empty() {
            return None;
        }
        Some(bytes)
    }

    fn list_dir(&mut self, path: &str) -> Vec<rkos_de_bin::launcher::DirEntry> {
        let mut result = Vec::new();
        let Ok(fd) = open(path, O_RDONLY | 0o200_000) else {
            return result;
        };
        let mut buffer = [0u8; 2048];
        loop {
            let n = unsafe {
                syscall3(
                    NR::getdents64,
                    fd as u64,
                    buffer.as_mut_ptr() as u64,
                    buffer.len() as u64,
                )
            };
            if n <= 0 {
                break;
            }
            let mut offset = 0usize;
            while offset + 19 <= n as usize {
                let record = &buffer[offset..];
                let record_len = u16::from_le_bytes([record[16], record[17]]) as usize;
                if record_len < 19 || offset + record_len > n as usize {
                    break;
                }
                let kind = record[18];
                let name_bytes = &record[19..record_len];
                let end = name_bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(name_bytes.len());
                let name = core::str::from_utf8(&name_bytes[..end]).unwrap_or("");
                if !name.is_empty() && name != "." && name != ".." {
                    result.push(rkos_de_bin::launcher::DirEntry {
                        name: name.into(),
                        is_elf: name.ends_with(".elf"),
                        executable: kind == 1, // DT_REG (exec bit not exposed by readdir)
                    });
                }
                offset += record_len;
            }
        }
        close(fd);
        result
    }
}

/// `fn(&str)` writer for `rkos-log` (fd 2).
pub fn log_writer(text: &str) {
    write(2, text.as_bytes());
}

pub fn exit(code: i32) -> ! {
    unsafe {
        syscall1(NR::exit_group, code as u64);
    }
    halt()
}

pub fn halt() -> ! {
    loop {
        core::hint::spin_loop();
        unsafe {
            asm!("wfi");
        }
    }
}

// ---------------------------------------------------------------------------
// Heap
// ---------------------------------------------------------------------------

/// Fixed desktop heap. The DE never grows its heap; the region is BSS-only
/// (NOBITS), so `de.elf` does not carry 32 MiB of zeros.
const HEAP_SIZE: usize = 32 * 1024 * 1024;

#[repr(align(4096))]
// The bytes are only ever reached through `heap_base`, which takes the
// address of the whole static; the payload field itself is never read.
#[allow(dead_code)]
struct HeapStorage([u8; HEAP_SIZE]);

// SAFETY: the heap is only touched through `DeAllocator`, which serialises
// every access with `HEAP_LOCK`.
static mut HEAP_STORAGE: HeapStorage = HeapStorage([0; HEAP_SIZE]);
static mut HEAP: FreeList = FreeList::new();
static HEAP_LOCK: AtomicBool = AtomicBool::new(false);

/// Global allocator facade over [`FreeList`].
///
/// Unlike the previous bump allocator this implements `dealloc`, so wallpaper
/// switches (several MiB per image) return their memory. Pointers outside the
/// heap - the surface shm mappings wrapped in `Vec`s - are ignored by
/// `FreeList::deallocate`.
pub struct DeAllocator;

#[global_allocator]
pub static ALLOC: DeAllocator = DeAllocator;

impl DeAllocator {
    /// Heap bytes currently allocated (for the `de: heap used` log line).
    pub fn used(&self) -> usize {
        lock_heap();
        // SAFETY: access is serialised by the lock.
        let used = unsafe { (*core::ptr::addr_of_mut!(HEAP)).used() };
        unlock_heap();
        used
    }

    /// Total heap size in bytes.
    pub fn capacity(&self) -> usize {
        HEAP_SIZE
    }
}

fn heap_base() -> *mut u8 {
    core::ptr::addr_of_mut!(HEAP_STORAGE) as *mut u8
}

fn lock_heap() {
    while HEAP_LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn unlock_heap() {
    HEAP_LOCK.store(false, Ordering::Release);
}

unsafe impl core::alloc::GlobalAlloc for DeAllocator {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        lock_heap();
        // SAFETY: access is serialised by the lock; the region lives for the
        // whole process.
        let pointer = unsafe {
            let heap = &mut *core::ptr::addr_of_mut!(HEAP);
            if heap.capacity() == 0 {
                heap.init(heap_base(), HEAP_SIZE);
            }
            heap.allocate(layout)
        };
        unlock_heap();
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, _layout: core::alloc::Layout) {
        lock_heap();
        // SAFETY: access is serialised by the lock.
        unsafe {
            (*core::ptr::addr_of_mut!(HEAP)).deallocate(pointer);
        }
        unlock_heap();
    }
}

/// Server-side surface id: `client * 1000 + client-chosen id`.
fn global_surface_id(client: u32, wire: u32) -> u32 {
    client.saturating_mul(1000).saturating_add(wire % 1000)
}

fn globalize_message(client: u32, message: SurfaceMessage) -> SurfaceMessage {
    let fix = |id: u32| global_surface_id(client, id);
    match message {
        SurfaceMessage::CreateSurface {
            id,
            width,
            height,
            format,
        } => SurfaceMessage::CreateSurface {
            id: fix(id),
            width,
            height,
            format,
        },
        SurfaceMessage::Attach { id, offset, stride } => SurfaceMessage::Attach {
            id: fix(id),
            offset,
            stride,
        },
        SurfaceMessage::Damage { id, rect } => SurfaceMessage::Damage { id: fix(id), rect },
        SurfaceMessage::Commit { id } => SurfaceMessage::Commit { id: fix(id) },
        SurfaceMessage::Destroy { id } => SurfaceMessage::Destroy { id: fix(id) },
        SurfaceMessage::SetTitle { id, title } => SurfaceMessage::SetTitle { id: fix(id), title },
        SurfaceMessage::RequestConfigure { id, width, height } => {
            SurfaceMessage::RequestConfigure {
                id: fix(id),
                width,
                height,
            }
        }
        other => other,
    }
}
