//! EL0 process supervisor: mount the system package, run `/system/start` at EL0,
//! expose the raw framebuffer/input devices, and dispatch syscalls.
//!
//! This is rkos process management, **not** the Linux compatibility layer. The
//! syscall numbers/frame are shared with the Linux ABI for compatibility, but
//! that is an implementation detail; only actual Linux-ABI mapping code may
//! log with the `linux-abi:` prefix.
//!
//! Compiled only with `--features linux-abi`. This is the only kernel file
//! that knows about `rkos-usermode`, `rkos-syscalls`, `rkos-vfs` and
//! `rkos-proc`; the desktop boot path is untouched when the feature is off.
//!
//! Phase B (docs/STRUCTURE.md):
//! * `/dev/fb0`  - the firmware/ramfb framebuffer as a raw `mmap` region,
//! * `/dev/input0` - key/pointer events in a fixed 8-byte `rkos_hid::wire` record format,
//! * `/system/start`     - the first userland process, with `execve` support.
//!
//! The kernel contains no drawing, window, theme or app policy.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use rkos_abi::{RkSndInfo, RKIO_SND_INFO, RKIO_SND_VOLUME, RKSND_FORMAT_S16_LE};
use rkos_linux_abi::abi::NR;
use rkos_linux_abi::traits::Clock;
use rkos_linux_abi::traits::FileTable;
use rkos_linux_abi::{Errno, Syscall, SyscallResult, UserMemory, UserPtr};
use rkos_pkg::Pkg;
use rkos_usermode::context::UserContext;
use rkos_usermode::devices::{
    self, FbInfo, FbMode, InputEvent, InputQueue, InputSource, FB0_FD, INPUT0_FD, SND0_FD,
};
use rkos_usermode::entry::{run_until_exit, RunResult};
use rkos_usermode::space::{MapError, MapFlags, MemKind, UserSpace, PAGE_SIZE, USER_MAX};
use rkos_usermode::syscall::{ExecContext, SyscallHandler};
use rkos_vfs::{FileTableState, SharedConsole, Tty};

use crate::drivers::virtio_input::VirtioInput;
use crate::drivers::virtio_mouse::{PointerEvent, VirtioMouse};
use crate::drivers::virtio_snd::VirtioSnd;
use crate::process_api::ProcessService;

/// User stack per program (1 MiB; BusyBox's shell needs a few hundred KiB).
const STACK_SIZE: u64 = 1024 * 1024;
/// `AT_FDCWD`: resolve an `openat` path relative to the process' cwd.
const AT_FDCWD: i32 = -100;

/// Processes per scheduling call (anti ping-pong budget). Covers the DE's five
/// auto-started apps (terminal, settings, sysinfo, files, gb) in one pass.
const SLICE_BUDGET: usize = 8;
/// Syscalls per child slice before the child is rotated out.
const SYSCALL_QUANTUM: u32 = 32;

/// PL031-backed wall clock for `clock_gettime`/`gettimeofday`.
struct KernelClock;

impl Clock for KernelClock {
    fn monotonic_ms(&self) -> u64 {
        crate::clock::uptime_ms()
    }

    fn realtime_ms(&self) -> u64 {
        crate::clock::now_epoch().saturating_mul(1000)
    }
}

static KERNEL_CLOCK: KernelClock = KernelClock;

// The rkos kernel executes from its identity map, so the user TTBR0 carries a
// copy of the kernel mappings (see `rkos_usermode::space`). The Linux ABI
// windows at 0x4000_0000 (brk) and 0x5000_0000 (mmap) fall inside that copy
// and cannot be handed to EL0. The runner relocates them to free VA ranges:
// brk into the 768 MiB gap below the MMIO window, mmap above RAM.
const USER_BRK_BASE: u64 = 0x0000_0000_1000_0000;
const USER_BRK_LIMIT: u64 = 0x0000_0000_1F00_0000;
const USER_MMAP_BASE: u64 = 0x0000_0020_0000_0000;
const USER_MMAP_END: u64 = 0x0000_0030_0000_0000;
/// User VA where `/dev/fb0` is mapped (64 GiB, far above RAM).
const USER_FB_BASE: u64 = 0x0000_0010_0000_0000;

const MAP_FIXED: u64 = 0x10;
const MREMAP_MAYMOVE: u64 = 1;
/// Linux `FIONREAD` for the input queue.
const FIONREAD: u64 = 0x541b;

fn page_up(value: u64) -> Option<u64> {
    value
        .checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
}

/// Where the framebuffer comes from; only ramfb can switch modes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FbSource {
    Ramfb,
    Gop,
}

/// Validated framebuffer service state: ABI info plus the visible byte length.
#[derive(Clone, Copy)]
struct FbSurface {
    info: FbInfo,
    len: u64,
    source: FbSource,
}

fn common_fb(info: rkos_common::FbInfo) -> Option<FbSurface> {
    let format = match info.format {
        rkos_common::FbFormat::Rgb32 => devices::FB_FORMAT_RGB32,
        rkos_common::FbFormat::Bgr32 => devices::FB_FORMAT_BGR32,
    };
    let len = info.stride_px as u64 * info.height as u64 * 4;
    if len == 0 {
        return None;
    }
    Some(FbSurface {
        info: FbInfo {
            width: info.width,
            height: info.height,
            stride_px: info.stride_px,
            format,
            addr: info.addr,
        },
        len,
        source: FbSource::Ramfb,
    })
}

/// Bring up `/dev/fb0`: prefer the mode-switchable ramfb device, fall back to
/// the firmware GOP framebuffer from BootInfo.
fn framebuffer_info(info: &rkos_common::BootInfo) -> Option<FbSurface> {
    if crate::drivers::ramfb::init_default().is_some() {
        if let Some(fb) = crate::drivers::ramfb::info() {
            return common_fb(fb);
        }
    }
    let fb = &info.framebuffer;
    if fb.base == 0 || fb.width == 0 || fb.height == 0 || fb.stride < fb.width {
        return None;
    }
    let format = match fb.pixel_format {
        1 => devices::FB_FORMAT_BGR32,
        2 => devices::FB_FORMAT_RGB565,
        _ => devices::FB_FORMAT_RGB32,
    };
    let len = fb.stride as u64 * fb.height as u64 * 4;
    if len == 0 || (fb.size != 0 && fb.size < len) {
        return None;
    }
    Some(FbSurface {
        info: FbInfo {
            width: fb.width,
            height: fb.height,
            stride_px: fb.stride,
            format,
            addr: fb.base,
        },
        len,
        source: FbSource::Gop,
    })
}

/// Headline of the kernel emergency screen for boot-time desktop failures.
const DESKTOP_FAILED: &str = "rkos: Desktop konnte nicht starten";

/// Draw the last-resort screen (UART/rklog are written by the reporter) and
/// halt the machine. Used for every fatal desktop-boot failure.
fn desktop_failed(lines: &[&str]) -> ! {
    crate::emergency::report(DESKTOP_FAILED, lines)
}

/// Entry point of the feature.
///
/// Returns `true` after `/system/start` exited successfully; the caller then
/// offers the UART emergency shell. A missing/invalid package, a missing start
/// program, a failed `execve` and a non-zero desktop exit paint the kernel
/// emergency screen and halt instead of leaving a black monitor behind.
pub fn run(boot: Option<&'static rkos_common::BootInfo>) -> bool {
    let Some(info) = boot else {
        rkos_log::logln!("proc: System-Paket fehlt");
        desktop_failed(&["BootInfo fehlt: kein System-Paket im Handoff"]);
    };
    if !info.has_package() {
        rkos_log::logln!("proc: kein System-Paket");
        desktop_failed(&["BootInfo ohne System-Paket (has_package=false)"]);
    }
    let size = info.package_size as usize;
    if size == 0 {
        rkos_log::logln!("proc: System-Paket ist leer");
        desktop_failed(&["System-Paket ist leer (0 Bytes)"]);
    }
    let Some(end) = info.package_base.checked_add(size as u64) else {
        rkos_log::logln!("proc: Paket-Adresse laeuft ueber");
        desktop_failed(&["System-Paket: Adresse laeuft ueber"]);
    };
    if info.package_base < crate::mmu::RAM_BASE || end > crate::mmu::ram_end() {
        rkos_log::logln!("proc: System-Paket ausserhalb des RAM");
        desktop_failed(&["System-Paket liegt ausserhalb des RAM"]);
    }
    // SAFETY: the bootloader allocated exactly this range and only reads it;
    // bounds were validated above.
    let bytes = unsafe { core::slice::from_raw_parts(info.package_base as *const u8, size) };
    let package = match Pkg::open(bytes) {
        Ok(package) => package,
        Err(error) => {
            rkos_log::logln!("proc: System-Paket ungueltig: {:?}", error);
            let mut line = crate::emergency::AsciiBuf::new();
            let _ = write!(&mut line, "System-Paket ungueltig: {:?}", error);
            desktop_failed(&[line.as_str()]);
        }
    };
    rkos_log::logln!("proc: System-Paket geoeffnet ({} Bytes)", size);
    // The package lives in bootloader-owned RAM; reserve it before any user
    // page is allocated (otherwise a large BSS overwrites later exec'd ELFs).
    rkos_usermode::frame::reserve_package(info.package_base, size as u64);

    // Mount the RKPK package as the read-only VFS root (PkgFs + TmpFs).
    let mut vfs = match rkos_vfs::Vfs::from_pkg(package) {
        Ok(vfs) => vfs,
        Err(error) => {
            rkos_log::logln!("proc: Paket-Mount fehlgeschlagen: {:?}", error);
            let mut line = crate::emergency::AsciiBuf::new();
            let _ = write!(&mut line, "Paket-Mount fehlgeschlagen: {:?}", error);
            desktop_failed(&[line.as_str()]);
        }
    };
    let _ = vfs.mount_devfs();
    crate::modules::mount_disk(&mut vfs);
    let console = rkos_vfs::shared_console(Tty::new(Box::new(crate::console::KernelUartIo::new())));
    let mut files = FileTableState::with_console(vfs, console.clone());
    if files.vfs().stat("/system/start").is_err() {
        rkos_log::logln!("proc: kein /system/start im Paket");
        desktop_failed(&["/system/start fehlt im System-Paket (ENOENT)"]);
    }

    // Raw framebuffer device. Geometry comes from the firmware handoff; the
    // kernel only forwards the bytes.
    let fb = framebuffer_info(info);
    match &fb {
        Some(fb) => rkos_log::logln!(
            "proc: /dev/fb0 {}x{} stride={} format={} pa={:#x}",
            fb.info.width,
            fb.info.height,
            fb.info.stride_px,
            fb.info.format,
            fb.info.addr
        ),
        None => rkos_log::logln!("proc: /dev/fb0 not available"),
    }

    // Claim virtio-input only once we know a Linux process will run; otherwise
    // the fallback desktop still needs the keyboard.
    let input = VirtioInput::init();
    let (width, height) = fb
        .as_ref()
        .map(|fb| (fb.info.width as i32, fb.info.height as i32))
        .unwrap_or((1024, 768));
    // SAFETY: single-threaded bring-up; the tablet transport is claimed once.
    let mouse = unsafe { VirtioMouse::init(width, height) };
    rkos_log::logln!(
        "proc: /dev/input0 {} (keyboard={}, pointer={})",
        if input.is_some() || mouse.is_some() {
            "ready"
        } else {
            "unavailable"
        },
        if input.is_some() { "yes" } else { "no" },
        if mouse.is_some() { "yes" } else { "no" }
    );
    let mut snd = VirtioSnd::init();
    if let Some(snd) = snd.as_mut() {
        snd.set_volume(200);
        let info = snd.info();
        rkos_log::logln!(
            "proc: /dev/snd ready ({} Hz, {} ch, S16, period {} B, buffer {} B)",
            info.rate,
            info.channels,
            info.period_bytes,
            info.buffer_bytes
        );
    } else {
        rkos_log::logln!("proc: /dev/snd not available");
    }
    let mut devices = Devices::new(fb, input, mouse, snd);
    crate::net::init();
    files.set_net(&crate::net::KERNEL_NET_SOCKETS);

    rkos_log::logln!("proc: start /system/start");
    let mut service = ProcessService::new();
    // One iteration per desktop generation. PID 1 asks for a userland restart
    // through `reboot(2)` (rkos command) and then exits; everything below
    // tears the old generation down so the next `/system/start` starts with a
    // clean process table, descriptor table and shared-memory arena.
    let start = loop {
        let start = run_init(
            &mut files,
            &console,
            &mut devices,
            &mut service,
        );
        if !service.take_userland_restart() {
            break start;
        }
        rkos_log::logln!("proc: userland restart");
        match &start {
            Ok(result) => rkos_log::logln!(
                "proc: userland restart (pid 1 exit code {})",
                result.code
            ),
            Err(errno) => rkos_log::logln!(
                "proc: userland restart (pid 1 start failed: {:?})",
                errno
            ),
        }
        // All address spaces, threads, zombies and blocked processes go away;
        // then the descriptor table (files/sockets/memfds) and the shared
        // memory arena are reset. `devices.end_process` already ran inside
        // `run_program`.
        service.shutdown_all();
        files.reset_user_fds();
        rkos_vfs::reset_shm_arena();
        rkos_log::logln!("proc: userland restart: fresh /system/start");
    };
    match start {
        Ok(result) if result.exited && result.code == 0 => {}
        Ok(result) if result.exited => {
            rkos_log::logln!("proc: /system/start exit code {}", result.code);
            let mut line = crate::emergency::AsciiBuf::new();
            let _ = write!(
                &mut line,
                "/system/start beendet mit Exit-Code {}",
                result.code
            );
            desktop_failed(&[line.as_str()]);
        }
        Ok(result) => {
            rkos_log::logln!("proc: /system/start crashed (code {})", result.code);
            let mut line = crate::emergency::AsciiBuf::new();
            let _ = write!(
                &mut line,
                "/system/start abgestuerzt (Code {})",
                result.code
            );
            desktop_failed(&[line.as_str()]);
        }
        Err(errno) => {
            rkos_log::logln_level!(
                rkos_log::LEVEL_ERR,
                "proc",
                "proc: exec /system/start failed: {}",
                crate::emergency::errno_name(errno)
            );
            let mut line = crate::emergency::AsciiBuf::new();
            let _ = write!(
                &mut line,
                "/system/start: {} (execve)",
                crate::emergency::errno_name(errno)
            );
            desktop_failed(&[line.as_str()]);
        }
    }

    // Self-test hook: a package may ship `/system/fb-deny`; the runner starts
    // it as a non-DE process to prove the write-protection policy.
    if files.vfs().stat("/system/fb-deny").is_ok() {
        let _ = run_program(
            &mut files,
            &console,
            &mut devices,
            &mut service,
            "/system/fb-deny",
            &["/system/fb-deny", "--readonly"],
            false,
        );
    }

    rkos_log::logln!("proc: /system/start beendet");
    rkos_log::logln!("proc: test OK");
    true
}

/// Load a program into a fresh address space and register it as a process.
///
/// The error is the errno the equivalent Linux `execve` would report, so the
/// boot path can show `ENOEXEC`/`ENOENT`/... on the emergency screen.
fn load_program(
    files: &mut FileTableState<'static>,
    _console: &SharedConsole,
    devices: &mut Devices,
    service: &mut ProcessService,
    path: &str,
    argv: &[&str],
    de: bool,
) -> Result<rkos_proc::Pid, Errno> {
    let data = match files.vfs().read_file(path) {
        Ok(data) => data,
        Err(error) => {
            rkos_log::logln_level!(
                rkos_log::LEVEL_ERR,
                "proc",
                "exec {} failed: not found ({:?})",
                path,
                error
            );
            return Err(Errno::NoEnt);
        }
    };
    let mut space = match UserSpace::new() {
        Ok(space) => space,
        Err(error) => {
            rkos_log::logln!("proc: exec {}: address space failed ({:?})", path, error);
            return Err(error.errno());
        }
    };
    let image = match rkos_usermode::elf::load(&mut space, &data) {
        Ok(image) => image,
        Err(error) => {
            rkos_log::logln_level!(
                rkos_log::LEVEL_ERR,
                "proc",
                "exec {} failed: ELF load ({:?})",
                path,
                error
            );
            return Err(Errno::NoExec);
        }
    };
    let sp = match rkos_usermode::stack::setup(
        &mut space,
        Some(&image),
        argv,
        &["PATH=/system:/apps", "HOME=/", "TERM=linux"],
        STACK_SIZE,
    ) {
        Ok(sp) => sp,
        Err(error) => {
            rkos_log::logln_level!(
                rkos_log::LEVEL_ERR,
                "proc",
                "exec {} failed: stack ({:?})",
                path,
                error
            );
            return Err(error);
        }
    };
    let _ = space.set_brk_window(USER_BRK_BASE, USER_BRK_LIMIT);
    let mut context = UserContext::new(image.entry, sp);
    context.tpidr_el0 = 0;
    rkos_log::logln!(
        "proc: exec {} ({} bytes, entry={:#x}, sp={:#x}, de={})",
        path,
        data.len(),
        image.entry,
        sp,
        de
    );
    // Establish the process role before its first syscall (`/dev/fb0` write
    // access, raw input). `run_loop` sets it again before each slice.
    devices.begin_process(de);
    let pid = match service.spawn_program(space, context) {
        Ok(pid) => pid,
        Err(error) => {
            rkos_log::logln!("proc: exec {}: no process slot ({:?})", path, error);
            return Err(error);
        }
    };
    rkos_log::logln!(
        "proc: loaded {} as pid {} (while-blocking scheduling)",
        path,
        pid
    );
    Ok(pid)
}

/// Single-program variant kept for the boot path: load, run once, report.
///
/// `run()` uses [`load_program`] + [`run_loop`]; this wrapper stays for call
/// sites that still start one program directly (fb-deny self-test, tests).
#[allow(dead_code)]
/// Run PID 1 through the resumable scheduler: a blocked `/system/start`
/// keeps its `UserSpace` and is resumed after `wake_expired`, instead of being
/// killed by the old single-shot `run_program` path.
fn run_init(
    files: &mut FileTableState<'static>,
    console: &SharedConsole,
    devices: &mut Devices,
    service: &mut ProcessService,
) -> Result<RunResult, Errno> {
    let pid = load_program(files, console, devices, service, "/system/start", &["/system/start"], true)?;
    devices.begin_process(true);
    let mut result = None;
    let mut last_log = 0u64;
    loop {
        if service.init_finished() {
            break;
        }
        let now = crate::timer::now_ms();
        service.wake_expired(now);
        devices.poll_net(now);
        crate::timer::set_wake_deadline(service.earliest_deadline());
        let Some(pid) = service.next_runnable() else {
            if !service.has_live_processes() {
                break;
            }
            crate::timer::set_wake_deadline(service.earliest_deadline());
            unsafe { core::arch::asm!("wfi", options(nomem, nostack)); }
            continue;
        };
        let Some((mut space, context)) = service.take_runtime(pid) else { continue; };
        if now.saturating_sub(last_log) >= 1000 {
            last_log = now;
            rkos_log::logln!("proc: run pid {} (queue {})", pid, service.queue_len());
        }
        let mut handler = KernelHandler {
            files, console: console.clone(), devices,
            brk: service.brk(pid), mmap_hint: service.mmap_hint(pid), pid,
            pending_exec: None, service, context,
            slice_syscalls: 0, quantum_yield: false, last_read: None,
            active: alloc::vec::Vec::new(),
        };
        handler.active.push(pid);
        handler.log_resume(pid, &space, &context);
        let run = run_until_exit(&mut space, &context, &mut handler);
        let quantum = handler.quantum_yield;
        let last_read = handler.last_read;
        drop(handler);
        if run.exited {
            rkos_log::logln!("proc: {} (pid {}) exit code {}", if pid == 1 { "/system/start" } else { "process" }, pid, run.code);
            let _ = service.exit_child(pid, run.code);
            space.destroy();
            if pid == 1 { result = Some(run); }
        } else if run.is_blocked() {
            // A cooperative quantum yield left EL0 *after* the syscall: the
            // handler already stored the resume frame with `x0 = result`, so
            // the syscall must not be re-executed. `run_init` also schedules
            // children (the terminal's wait4 blocks, then the child is taken
            // from the run queue); rewinding a child's read here re-read the
            // next block at the already advanced file offset and silently
            // dropped the block that was read first.
            let mut resume = service.context(pid).unwrap_or(context);
            if let Some(pc) = rkos_usermode::blocked_resume_pc(resume.pc, quantum) {
                // A real blocking syscall: the saved frame points after the
                // SVC, so re-execute it on resume (idempotent poll/sleep).
                // A read that already returned bytes must never land here.
                if let Some((fd, _, count, Ok(read))) = last_read {
                    if read > 0 {
                        rkos_log::logln!(
                            "proc: WARN read retry pid={} fd={} count={} ret={}",
                            pid,
                            fd,
                            count,
                            read
                        );
                    }
                }
                resume.pc = pc;
                service.restore_saved_args(pid, &mut resume);
                service.set_context(pid, resume);
            }
            service.put_space(pid, space);
        } else {
            rkos_log::logln_level!(rkos_log::LEVEL_ERR, "proc", "proc: pid {} crashed: EL0 memory fault (code {})", pid, run.code);
            let _ = service.kill_child(pid);
            space.destroy();
            if pid == 1 { result = Some(run); }
        }
    }
    devices.end_process();
    result.ok_or(Errno::NoSys)
}

fn run_program(
    files: &mut FileTableState<'static>,
    console: &SharedConsole,
    devices: &mut Devices,
    service: &mut ProcessService,
    path: &str,
    argv: &[&str],
    de: bool,
) -> Result<RunResult, Errno> {
    let pid = load_program(files, console, devices, service, path, argv, de)?;
    let Some((mut space, context)) = service.take_runtime(pid) else {
        return Err(Errno::NoSys);
    };
    let mut handler = KernelHandler {
        files,
        console: console.clone(),
        devices,
        brk: service.brk(pid),
        mmap_hint: service.mmap_hint(pid),
        pid,
        pending_exec: None,
        service,
        context,
        slice_syscalls: 0,
        quantum_yield: false,
        last_read: None,
        active: alloc::vec::Vec::new(),
    };
    handler.active.push(pid);
    handler.log_resume(pid, &space, &context);
    let result = run_until_exit(&mut space, &context, &mut handler);
    drop(handler);
    devices.end_process();
    if result.exited {
        rkos_log::logln!("proc: {} (pid {}) exit code {}", path, pid, result.code);
        let _ = service.exit_child(pid, result.code);
    } else {
        rkos_log::logln_level!(
            rkos_log::LEVEL_ERR,
            "proc",
            "proc: pid {} crashed: EL0 memory fault (code {}), SIGSEGV to parent",
            pid,
            result.code
        );
        let _ = service.kill_child(pid);
    }
    service.put_space(pid, space);
    Ok(result)
}

/// Cooperative scheduler loop: run the next runnable process until it exits,
/// blocks or yields, wake timed-out processes and repeat until PID 1 is gone.
///
/// Blocking happens in two places: a process that parks in `poll`/`sleep`
/// leaves EL0 (`SyscallHandler::take_block`), and a blocking process also gives
/// its children one slice through [`KernelHandler::run_runnable`].
fn run_loop(
    files: &mut FileTableState<'static>,
    console: &SharedConsole,
    devices: &mut Devices,
    service: &mut ProcessService,
) -> bool {
    let mut ran = false;
    let mut last_run_log = 0u64;
    devices.begin_process(true);
    loop {
        if service.init_finished() {
            break;
        }
        let now = crate::timer::now_ms();
        service.wake_expired(now);
        devices.poll_net(now);
        let Some(pid) = service.next_runnable() else {
            if !service.has_live_processes() {
                break;
            }
            crate::timer::sleep_ms(1);
            continue;
        };
        let Some((mut space, context)) = service.take_runtime(pid) else {
            continue;
        };
        if now.saturating_sub(last_run_log) >= 1000 {
            last_run_log = now;
            rkos_log::logln!("proc: run pid {} (queue {})", pid, service.queue_len());
        }
        let mut handler = KernelHandler {
            files: &mut *files,
            console: console.clone(),
            devices: &mut *devices,
            brk: service.brk(pid),
            mmap_hint: service.mmap_hint(pid),
            pid,
            pending_exec: None,
            service: &mut *service,
            context,
            slice_syscalls: 0,
            quantum_yield: false,
            last_read: None,
            active: alloc::vec::Vec::new(),
        };
        handler.log_resume(pid, &space, &context);
        let result = run_until_exit(&mut space, &context, &mut handler);
        drop(handler);
        ran = true;
        if result.exited {
            rkos_log::logln!("proc: pid {} exit code {}", pid, result.code);
            let _ = service.exit_child(pid, result.code);
            space.destroy();
        } else if result.is_blocked() {
            service.put_space(pid, space);
        } else {
            rkos_log::logln_level!(
                rkos_log::LEVEL_ERR,
                "proc",
                "proc: pid {} crashed: EL0 memory fault (code {}), SIGSEGV to parent",
                pid,
                result.code
            );
            let _ = service.kill_child(pid);
            space.destroy();
        }
    }
    devices.end_process();
    rkos_log::logln!(
        "proc: scheduler loop end (live processes: {})",
        service.has_live_processes()
    );
    ran
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

struct VirtioInputSource {
    keyboard: Option<VirtioInput>,
    mouse: Option<VirtioMouse>,
}

impl VirtioInputSource {
    fn present(&self) -> bool {
        self.keyboard.is_some() || self.mouse.is_some()
    }
}

const WIRE_SOURCE: u8 = 1 << 4; // virtio-input

fn key_to_wire(key: rkos_terminal::Key, pressed: bool) -> InputEvent {
    use devices::{
        KEY_BACKSPACE, KEY_CHAR, KEY_CTRL_D, KEY_CTRL_L, KEY_CTRL_R, KEY_DELETE, KEY_DOWN, KEY_END,
        KEY_ENTER, KEY_ESCAPE, KEY_F1, KEY_HOME, KEY_INTERRUPT, KEY_LEFT, KEY_RIGHT, KEY_TAB,
        KEY_UNKNOWN, KEY_UP,
    };
    let (code, value) = match key {
        rkos_terminal::Key::Char(ch) => (KEY_CHAR, ch as u32),
        rkos_terminal::Key::Enter => (KEY_ENTER, 0),
        rkos_terminal::Key::Backspace => (KEY_BACKSPACE, 0),
        rkos_terminal::Key::Tab => (KEY_TAB, 0),
        rkos_terminal::Key::Escape => (KEY_ESCAPE, 0),
        rkos_terminal::Key::Up => (KEY_UP, 0),
        rkos_terminal::Key::Down => (KEY_DOWN, 0),
        rkos_terminal::Key::Left => (KEY_LEFT, 0),
        rkos_terminal::Key::Right => (KEY_RIGHT, 0),
        rkos_terminal::Key::Home => (KEY_HOME, 0),
        rkos_terminal::Key::End => (KEY_END, 0),
        rkos_terminal::Key::Delete => (KEY_DELETE, 0),
        rkos_terminal::Key::Interrupt => (KEY_INTERRUPT, 0),
        rkos_terminal::Key::CtrlL => (KEY_CTRL_L, 0),
        rkos_terminal::Key::CtrlD => (KEY_CTRL_D, 0),
        rkos_terminal::Key::CtrlR => (KEY_CTRL_R, 0),
        rkos_terminal::Key::F(number) => (KEY_F1 + number.saturating_sub(1) as u16, 0),
        _ => (KEY_UNKNOWN, 0),
    };
    let mut record = InputEvent::key(code, value, pressed);
    record.flags |= WIRE_SOURCE;
    record
}

fn pointer_to_wire(event: PointerEvent) -> InputEvent {
    match event {
        PointerEvent::Move { x, y } => InputEvent::new(
            devices::KIND_MOVE,
            WIRE_SOURCE | 1,
            0,
            (x.clamp(0, u16::MAX as i32) as u32) | ((y.clamp(0, u16::MAX as i32) as u32) << 16),
        ),
        PointerEvent::Button { button, pressed } => InputEvent::new(
            devices::KIND_BUTTON,
            WIRE_SOURCE | if pressed { 1 } else { 0 },
            devices::BUTTON_LEFT.saturating_add(button as u16),
            0,
        ),
        PointerEvent::Wheel { delta } => {
            InputEvent::new(devices::KIND_WHEEL, WIRE_SOURCE, 0, delta as i32 as u32)
        }
    }
}

impl InputSource for VirtioInputSource {
    fn poll_event(&mut self) -> Option<InputEvent> {
        // Keyboard first: presses and releases in the fixed wire format.
        if let Some(keyboard) = self.keyboard.as_mut() {
            // Bound the loop so a burst of modifier/SYN events cannot spin.
            for _ in 0..64 {
                let Some(raw) = keyboard.poll_event() else {
                    break;
                };
                if raw.ev_type != 1 {
                    continue;
                }
                if let Some((key, pressed)) = keyboard.key_transition(raw) {
                    rkos_log::logln!(
                        "input: key code={} value={} pressed={} key={:?}",
                        raw.code,
                        raw.value,
                        pressed,
                        key
                    );
                    return Some(key_to_wire(key, pressed));
                }
            }
        }
        // Pointer: absolute move, left button press/release, wheel.
        let mouse = self.mouse.as_mut()?;
        let event = mouse.poll()?;
        Some(pointer_to_wire(event))
    }
}

/// Framebuffer and input state shared by the programs of one boot.
struct Devices {
    fb: Option<FbSurface>,
    fb_writable: bool,
    fb_open: bool,
    fb_map: Option<(u64, u64)>,
    fb_map_hint: u64,
    input: VirtioInputSource,
    input_open: bool,
    input_nonblock: bool,
    input_queue: InputQueue,
    snd: Option<VirtioSnd>,
    snd_open: bool,
    /// Set by a blocking device operation; the runner leaves EL0 and the
    /// process becomes runnable again on the next scheduler turn.
    blocked: bool,
    /// Log throttle for `pid N blocked` / `run pid N`.
    last_block_log_ms: u64,
    /// Per-PID throttle for `proc: run pid N` (index = pid & 63), so every app
    /// shows up at its own 1/s rate instead of one global line.
    run_log_ms: [u64; 64],
    /// Per-PID throttle for the verbose resume diagnostic (`fd-trace`).
    #[cfg(feature = "fd-trace")]
    resume_log_ms: [u64; 64],
    /// Per-PID throttle for the verbose rewind diagnostic (`fd-trace`).
    #[cfg(feature = "fd-trace")]
    rewind_log_ms: [u64; 64],
    /// Throttle for the once-per-second run-queue summary.
    queue_log_ms: u64,
}

impl Devices {
    fn new(
        fb: Option<FbSurface>,
        keyboard: Option<VirtioInput>,
        mouse: Option<VirtioMouse>,
        snd: Option<VirtioSnd>,
    ) -> Self {
        Self {
            fb,
            fb_writable: false,
            fb_open: false,
            fb_map: None,
            fb_map_hint: USER_FB_BASE,
            input: VirtioInputSource { keyboard, mouse },
            input_open: false,
            input_nonblock: false,
            input_queue: InputQueue::new(),
            snd,
            snd_open: false,
            blocked: false,
            last_block_log_ms: 0,
            run_log_ms: [0; 64],
            #[cfg(feature = "fd-trace")]
            resume_log_ms: [0; 64],
            #[cfg(feature = "fd-trace")]
            rewind_log_ms: [0; 64],
            queue_log_ms: 0,
        }
    }

    /// Poll the network stack (no-op without a NIC).  Called from the
    /// scheduler loops next to `wake_expired`, never from an extra loop.
    fn poll_net(&mut self, now_ms: u64) {
        crate::net::poll(now_ms);
    }

    fn begin_process(&mut self, de: bool) {
        self.fb_writable = de;
        self.fb_open = false;
        self.fb_map = None;
        self.fb_map_hint = USER_FB_BASE;
        self.input_open = false;
        self.input_nonblock = false;
        self.input_queue.clear();
        self.blocked = false;
        self.snd_open = false;
    }

    fn end_process(&mut self) {
        self.fb_open = false;
        self.fb_map = None;
        self.input_open = false;
        self.snd_open = false;
    }

    fn next_event(&mut self) -> Option<InputEvent> {
        if let Some(event) = self.input_queue.pop() {
            return Some(event);
        }
        let event = self.input.poll_event()?;
        Some(event)
    }

    fn open(&mut self, path: &[u8], flags: u32) -> Option<SyscallResult> {
        if path == b"/dev/fb0" || path == b"dev/fb0" {
            let Some(_) = self.fb else {
                return Some(Err(Errno::NoDev));
            };
            let access = flags & devices::O_ACCMODE;
            let writable = access == devices::O_WRONLY || access == devices::O_RDWR;
            if writable && !self.fb_writable {
                return Some(Err(Errno::Access));
            }
            self.fb_open = true;
            return Some(Ok(FB0_FD as u64));
        }
        if path == b"/dev/snd" || path == b"dev/snd" {
            if self.snd.is_none() {
                return Some(Err(Errno::NoDev));
            }
            self.snd_open = true;
            return Some(Ok(SND0_FD as u64));
        }
        if path == b"/dev/input0" || path == b"dev/input0" {
            // Raw input belongs to the DE; apps receive events through the
            // surface protocol, never directly.
            if !self.fb_writable {
                return Some(Err(Errno::Access));
            }
            self.input_open = true;
            self.input_nonblock = flags & devices::O_NONBLOCK != 0;
            return Some(Ok(INPUT0_FD as u64));
        }
        None
    }

    fn close(&mut self, fd: u64) -> Option<SyscallResult> {
        if fd == FB0_FD as u64 {
            self.fb_open = false;
            return Some(Ok(0));
        }
        if fd == INPUT0_FD as u64 {
            self.input_open = false;
            self.input_queue.clear();
            return Some(Ok(0));
        }
        if fd == SND0_FD as u64 {
            self.snd_open = false;
            return Some(Ok(0));
        }
        None
    }

    /// `write(/dev/snd)`: S16-LE stereo frames (48 kHz, interleaved).
    fn write(
        &mut self,
        space: &UserSpace,
        fd: u64,
        pointer: u64,
        count: u64,
    ) -> Option<SyscallResult> {
        if fd != SND0_FD as u64 {
            return None;
        }
        let Some(snd) = self.snd.as_mut() else {
            return Some(Err(Errno::NoDev));
        };
        if !self.snd_open {
            return Some(Err(Errno::BadF));
        }
        if count == 0 {
            return Some(Ok(0));
        }
        if count % 4 != 0 {
            return Some(Err(Errno::Inval));
        }
        let frames = (count / 4).min(1024) as usize;
        let mut bytes = [0u8; 4096];
        let len = frames * 4;
        if space
            .copy_from_user(UserPtr::new(pointer), &mut bytes[..len])
            .is_err()
        {
            return Some(Err(Errno::Fault));
        }
        let mut samples = [0i16; 2048];
        for index in 0..frames * 2 {
            samples[index] = i16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]);
        }
        match snd.write_frames(&samples[..frames * 2]) {
            Ok(0) => Some(Err(Errno::Again)),
            Ok(written) => Some(Ok((written * 4) as u64)),
            Err(_) => Some(Err(Errno::Io)),
        }
    }

    /// `ppoll` support for `/dev/snd` (`POLLOUT` while a Tx slot is free).
    fn poll(&mut self, space: &UserSpace, fds: u64, nfds: u64) -> Option<SyscallResult> {
        const POLLOUT: i16 = 0x4;
        const POLLERR: i16 = 0x8;
        if fds == 0 || nfds == 0 {
            return None;
        }
        let count = nfds.min(16) as usize;
        let mut any_snd = false;
        let mut ready = 0u64;
        for index in 0..count {
            let address = fds + (index as u64) * 8;
            let mut bytes = [0u8; 8];
            if space
                .copy_from_user(UserPtr::new(address), &mut bytes)
                .is_err()
            {
                return Some(Err(Errno::Fault));
            }
            let fd = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let mut revents = 0i16;
            if fd == SND0_FD {
                any_snd = true;
                if self.snd_open && self.snd.as_mut().is_some_and(|snd| snd.writable()) {
                    revents |= POLLOUT;
                } else {
                    revents |= POLLERR;
                }
            }
            if revents != 0 {
                ready += 1;
            }
            bytes[6..8].copy_from_slice(&revents.to_le_bytes());
            if space.copy_to_user(UserPtr::new(address), &bytes).is_err() {
                return Some(Err(Errno::Fault));
            }
        }
        if any_snd {
            Some(Ok(ready))
        } else {
            None
        }
    }

    fn read(
        &mut self,
        space: &UserSpace,
        fd: u64,
        pointer: u64,
        count: u64,
    ) -> Option<SyscallResult> {
        if fd != INPUT0_FD as u64 {
            return if fd == FB0_FD as u64 {
                Some(Err(Errno::BadF))
            } else {
                None
            };
        }
        if !self.input_open {
            return Some(Err(Errno::BadF));
        }
        if count == 0 {
            return Some(Ok(0));
        }
        if count < devices::INPUT_EVENT_SIZE as u64 {
            return Some(Err(Errno::Inval));
        }
        let max_events = core::cmp::min(count / devices::INPUT_EVENT_SIZE as u64, 8) as usize;
        let mut buffer = [0u8; devices::INPUT_EVENT_SIZE * 8];
        let mut used = 0usize;
        while used / devices::INPUT_EVENT_SIZE < max_events {
            let Some(event) = self.next_event() else {
                break;
            };
            let bytes = event.to_bytes();
            buffer[used..used + devices::INPUT_EVENT_SIZE].copy_from_slice(&bytes);
            used += devices::INPUT_EVENT_SIZE;
        }
        if used == 0 {
            if self.input_nonblock {
                return Some(Err(Errno::Again));
            }
            if !self.input.present() {
                return Some(Err(Errno::NoDev));
            }
            // Blocking read: yield to the kernel scheduler. The syscall is
            // retried when the process resumes and an event may have arrived.
            self.blocked = true;
            return Some(Err(Errno::Again));
        }
        if space
            .copy_to_user(UserPtr::new(pointer), &buffer[..used])
            .is_err()
        {
            return Some(Err(Errno::Fault));
        }
        Some(Ok(used as u64))
    }

    /// Apply a display mode change through the ramfb driver and refresh the
    /// service state. GOP framebuffers cannot switch modes.
    fn apply_mode(&mut self, space: &mut UserSpace, width: u32, height: u32) -> SyscallResult {
        let Some(surface) = self.fb else {
            return Err(Errno::NoDev);
        };
        if surface.source == FbSource::Gop {
            return Err(Errno::NotSupp);
        }
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(Errno::Inval);
        }
        match crate::drivers::ramfb::set_mode(width as usize, height as usize) {
            Ok(()) => {}
            Err(crate::drivers::ramfb::RamfbError::InvalidMode) => return Err(Errno::Inval),
            Err(crate::drivers::ramfb::RamfbError::Unsupported) => return Err(Errno::NotSupp),
            Err(_) => return Err(Errno::Io),
        }
        let Some(fb) = crate::drivers::ramfb::info() else {
            return Err(Errno::Io);
        };
        let Some(new_surface) = common_fb(fb) else {
            return Err(Errno::Io);
        };
        if let Some((va, len)) = self.fb_map.take() {
            let _ = space.unmap_physical(va, len);
        }
        let (new_w, new_h) = (
            new_surface.info.width as i32,
            new_surface.info.height as i32,
        );
        self.fb = Some(new_surface);
        // The tablet reports absolute coordinates in its own range; the driver
        // turns them into pixels with the screen size captured at init. Without
        // this update the pointer kept the old scale after a mode change.
        if let Some(mouse) = self.input.mouse.as_mut() {
            mouse.set_screen_size(new_w, new_h);
        }
        Ok(0)
    }

    fn ioctl(
        &mut self,
        space: &mut UserSpace,
        fd: u64,
        request: u64,
        argument: u64,
    ) -> Option<SyscallResult> {
        if fd == SND0_FD as u64 {
            let Some(snd) = self.snd.as_mut() else {
                return Some(Err(Errno::NoDev));
            };
            if !self.snd_open {
                return Some(Err(Errno::BadF));
            }
            match request {
                value if value == RKIO_SND_INFO as u64 => {
                    let info = snd.info();
                    let value = RkSndInfo {
                        rate: info.rate,
                        channels: info.channels as u16,
                        format: RKSND_FORMAT_S16_LE,
                        period_frames: (info.period_bytes / 4) as u32,
                        buffer_frames: (info.buffer_bytes / 4) as u32,
                    };
                    let mut bytes = [0u8; core::mem::size_of::<RkSndInfo>()];
                    bytes[0..4].copy_from_slice(&value.rate.to_le_bytes());
                    bytes[4..6].copy_from_slice(&value.channels.to_le_bytes());
                    bytes[6..8].copy_from_slice(&value.format.to_le_bytes());
                    bytes[8..12].copy_from_slice(&value.period_frames.to_le_bytes());
                    bytes[12..16].copy_from_slice(&value.buffer_frames.to_le_bytes());
                    if space.copy_to_user(UserPtr::new(argument), &bytes).is_err() {
                        return Some(Err(Errno::Fault));
                    }
                    return Some(Ok(0));
                }
                value if value == RKIO_SND_VOLUME as u64 => {
                    snd.set_volume((argument & 0xff) as u8);
                    return Some(Ok(0));
                }
                _ => return Some(Err(Errno::NotTy)),
            }
        }
        if fd == FB0_FD as u64 {
            let Some(surface) = self.fb else {
                return Some(Err(Errno::NoDev));
            };
            match request {
                devices::FBIOGETINFO => {
                    let info = surface.info;
                    let mut bytes = [0u8; devices::FB_INFO_SIZE];
                    bytes[0..4].copy_from_slice(&info.width.to_le_bytes());
                    bytes[4..8].copy_from_slice(&info.height.to_le_bytes());
                    bytes[8..12].copy_from_slice(&info.stride_px.to_le_bytes());
                    bytes[12..16].copy_from_slice(&info.format.to_le_bytes());
                    bytes[16..24].copy_from_slice(&info.addr.to_le_bytes());
                    if space.copy_to_user(UserPtr::new(argument), &bytes).is_err() {
                        return Some(Err(Errno::Fault));
                    }
                    return Some(Ok(0));
                }
                devices::FBIOGETMODE => {
                    let mode = FbMode {
                        width: surface.info.width,
                        height: surface.info.height,
                    };
                    let mut bytes = [0u8; devices::FB_MODE_SIZE];
                    bytes[0..4].copy_from_slice(&mode.width.to_le_bytes());
                    bytes[4..8].copy_from_slice(&mode.height.to_le_bytes());
                    if space.copy_to_user(UserPtr::new(argument), &bytes).is_err() {
                        return Some(Err(Errno::Fault));
                    }
                    return Some(Ok(0));
                }
                devices::FBIOSETMODE => {
                    let mut bytes = [0u8; devices::FB_MODE_SIZE];
                    if space
                        .copy_from_user(UserPtr::new(argument), &mut bytes)
                        .is_err()
                    {
                        return Some(Err(Errno::Fault));
                    }
                    let width = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    let height = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                    return Some(self.apply_mode(space, width, height));
                }
                devices::FBIOGET_VSCREENINFO => {
                    let mut var: devices::FbVarScreenInfo = unsafe { core::mem::zeroed() };
                    var.xres = surface.info.width;
                    var.yres = surface.info.height;
                    var.xres_virtual = surface.info.width;
                    var.yres_virtual = surface.info.height;
                    var.bits_per_pixel = 32;
                    var.red.offset = 16;
                    var.red.length = 8;
                    var.green.offset = 8;
                    var.green.length = 8;
                    var.blue.offset = 0;
                    var.blue.length = 8;
                    var.transp.offset = 24;
                    var.transp.length = 8;
                    let mut bytes = [0u8; devices::FB_VAR_SCREENINFO_SIZE];
                    // SAFETY: `var` is fully zero-initialised POD with size 160.
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            &var as *const _ as *const u8,
                            bytes.as_mut_ptr(),
                            bytes.len(),
                        );
                    }
                    if space.copy_to_user(UserPtr::new(argument), &bytes).is_err() {
                        return Some(Err(Errno::Fault));
                    }
                    return Some(Ok(0));
                }
                devices::FBIOGET_FSCREENINFO => {
                    let mut fix: devices::FbFixScreenInfo = unsafe { core::mem::zeroed() };
                    fix.id[..4].copy_from_slice(b"rkos");
                    fix.smem_start = surface.info.addr;
                    fix.smem_len = surface.len as u32;
                    fix.visual = 2; // FB_VISUAL_TRUECOLOR
                    fix.line_length = surface.info.stride_px * 4;
                    fix.capabilities = 0;
                    let mut bytes = [0u8; devices::FB_FIX_SCREENINFO_SIZE];
                    // SAFETY: `fix` is fully zero-initialised POD with size 80.
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            &fix as *const _ as *const u8,
                            bytes.as_mut_ptr(),
                            bytes.len(),
                        );
                    }
                    if space.copy_to_user(UserPtr::new(argument), &bytes).is_err() {
                        return Some(Err(Errno::Fault));
                    }
                    return Some(Ok(0));
                }
                devices::FBIOPUT_VSCREENINFO => {
                    let mut bytes = [0u8; devices::FB_VAR_SCREENINFO_SIZE];
                    if space
                        .copy_from_user(UserPtr::new(argument), &mut bytes)
                        .is_err()
                    {
                        return Some(Err(Errno::Fault));
                    }
                    let width = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    let height = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                    return Some(self.apply_mode(space, width, height));
                }
                devices::FBIOFLUSH => {
                    flush_framebuffer(&surface.info);
                    return Some(Ok(0));
                }
                _ => return Some(Err(Errno::Inval)),
            }
        }
        if fd == INPUT0_FD as u64 {
            if request == FIONREAD {
                let pending = self.input_queue.len() as i32;
                if space
                    .copy_to_user(UserPtr::new(argument), &pending.to_le_bytes())
                    .is_err()
                {
                    return Some(Err(Errno::Fault));
                }
                return Some(Ok(0));
            }
            return Some(Err(Errno::NotTy));
        }
        None
    }

    /// Map the framebuffer for `mmap`. Returns `None` for a non-device fd.
    fn mmap(&mut self, space: &mut UserSpace, call: &Syscall) -> Option<SyscallResult> {
        if call.args.a4 != FB0_FD as u64 {
            return None;
        }
        let Some(surface) = self.fb else {
            return Some(Err(Errno::NoDev));
        };
        if !self.fb_open {
            return Some(Err(Errno::BadF));
        }
        if call.args.a5 != 0 {
            return Some(Err(Errno::Inval));
        }
        let Some(size) = page_up(call.args.a1) else {
            return Some(Err(Errno::Inval));
        };
        let Some(usable) = page_up(surface.len) else {
            return Some(Err(Errno::Inval));
        };
        if size == 0 || size > usable {
            return Some(Err(Errno::Inval));
        }
        let writable = call.args.a2 & devices::PROT_WRITE != 0;
        if writable && !self.fb_writable {
            return Some(Err(Errno::Access));
        }
        let fixed = call.args.a3 & MAP_FIXED != 0 && call.args.a0 != 0;
        let address = if fixed {
            call.args.a0 & !(PAGE_SIZE - 1)
        } else {
            self.fb_map_hint
        };
        if let Some((old_va, old_len)) = self.fb_map.take() {
            let _ = space.unmap_physical(old_va, old_len);
        }
        let flags = MapFlags {
            kind: MemKind::Device,
            executable: false,
            user: true,
            writable,
        };
        match space.map_physical(address, surface.info.addr, size, flags) {
            Ok(()) => {
                self.fb_map = Some((address, size));
                self.fb_map_hint = address.saturating_add(size);
                Some(Ok(address))
            }
            Err(error) => Some(Err(error.errno())),
        }
    }

    fn munmap(&mut self, space: &mut UserSpace, start: u64, len: u64) -> Option<SyscallResult> {
        if let Some((mapped_start, mapped_len)) = self.fb_map {
            if start < mapped_start + mapped_len && mapped_start < start + len {
                let _ = space.unmap_physical(mapped_start, mapped_len);
                self.fb_map = None;
                return Some(Ok(0));
            }
        }
        None
    }
}

fn flush_framebuffer(info: &FbInfo) {
    let pages = devices::framebuffer_len(info).div_ceil(PAGE_SIZE);
    for index in 0..pages {
        rkos_usermode::frame::clean_inval_dcache(info.addr + index * PAGE_SIZE);
    }
    rkos_usermode::frame::sync_caches();
}

// ---------------------------------------------------------------------------
// Syscall bridge
// ---------------------------------------------------------------------------

/// Console adapter handed to the syscall dispatcher. It borrows the shared
/// console only for the duration of one read/write, so a console `ioctl` from
/// the VFS can borrow it independently (the old dispatch kept the RefCell
/// borrowed for the whole syscall and panicked with "already borrowed").
struct ConsoleProxy<'a> {
    console: &'a SharedConsole,
}

impl rkos_linux_abi::traits::Console for ConsoleProxy<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, rkos_linux_abi::Errno> {
        let mut console = self.console.try_borrow_mut().map_err(|_| rkos_linux_abi::Errno::Busy)?;
        console.read(buf)
    }
    fn write(&mut self, buf: &[u8]) -> Result<usize, rkos_linux_abi::Errno> {
        let mut console = self.console.try_borrow_mut().map_err(|_| rkos_linux_abi::Errno::Busy)?;
        console.write(buf)
    }
}

struct KernelHandler<'a> {
    files: &'a mut FileTableState<'static>,
    console: SharedConsole,
    devices: &'a mut Devices,
    brk: u64,
    mmap_hint: u64,
    pid: rkos_proc::Pid,
    pending_exec: Option<ExecContext>,
    /// Process table, address spaces and saved contexts of the boot.
    service: &'a mut ProcessService,
    /// EL0 register state at the current `svc` (set by the runner before every
    /// call). `fork` derives the child's start context from it.
    context: UserContext,
    /// Syscalls in the current child slice (cooperative quantum).
    slice_syscalls: u32,
    /// The last yield was the quantum: resume after the syscall, do not
    /// re-execute it.
    quantum_yield: bool,
    /// Last `read` syscall result of the running process: `(fd, user_ptr,
    /// count, result)`. A scheduler rewind of a read that already returned
    /// bytes would drop them, so that combination is reported as a warning.
    last_read: Option<(u64, u64, u64, SyscallResult)>,
    /// Processes currently executing on this kernel stack (root first). The
    /// scheduler must never re-enter an ancestor: a child's `ppoll` slice runs
    /// siblings, not the parent that is suspended inside our handler.
    active: alloc::vec::Vec<rkos_proc::Pid>,
}

impl KernelHandler<'_> {
    fn read_path(space: &UserSpace, pointer: u64) -> Result<String, Errno> {
        let text = space
            .copy_string_from_user(UserPtr::new(pointer), 256)
            .map_err(|_| Errno::Fault)?;
        Ok(String::from(text))
    }

    fn read_strings(space: &UserSpace, pointer: u64, max: usize) -> Result<Vec<String>, Errno> {
        let mut values = Vec::new();
        if pointer == 0 {
            return Ok(values);
        }
        for index in 0..max {
            let slot = pointer.checked_add(index as u64 * 8).ok_or(Errno::Fault)?;
            let address = space.read_u64(slot).map_err(|_| Errno::Fault)?;
            if address == 0 {
                break;
            }
            let text = space
                .copy_string_from_user(UserPtr::new(address), 4096)
                .map_err(|_| Errno::Fault)?;
            values.try_reserve(1).map_err(|_| Errno::NoMem)?;
            values.push(String::from(text));
        }
        Ok(values)
    }

    /// Read a `struct timespec` (seconds, nanoseconds) as milliseconds, capped
    /// to one minute so a bogus value cannot park a process forever.
    fn read_timespec_ms(space: &UserSpace, pointer: u64) -> Option<u64> {
        if pointer == 0 {
            return None;
        }
        let seconds = space.read_u64(pointer).ok()?;
        let nanos = space.read_u64(pointer.checked_add(8)?).ok()?;
        let millis = seconds.checked_mul(1000)?.checked_add(nanos / 1_000_000)?;
        Some(millis.min(60_000))
    }

    /// `execve`: build a fresh address space first (so a failed load leaves the
    /// old image intact), then install it and report the new entry context.
    /// `clone(2)`/`fork(2)`: clone the address space, register the child with
    /// `rkos-proc` and store its resume context (the parent's `svc` frame with
    /// `x0 = 0`). The child runs when the parent waits (sequential model).
    fn clone_process(&mut self, space: &mut UserSpace, call: &Syscall) -> SyscallResult {
        const CLONE_VM: u64 = 0x0000_0100;
        const CLONE_THREAD: u64 = 0x0001_0000;
        const CLONE_SETTLS: u64 = 0x0008_0000;
        const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
        const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
        let flags = call.args.a0;
        let stack = call.args.a1;
        let parent_tid = call.args.a2;
        let tls = call.args.a3;
        let child_tid = call.args.a4;

        // Threads: shared address space, own TID, own stack and EL0 context.
        if flags & CLONE_THREAD != 0 {
            if flags & CLONE_VM == 0 {
                return Err(Errno::Inval);
            }
            if stack == 0 || stack & 0xf != 0 {
                rkos_log::logln!("proc: thread clone: invalid stack {:#x}", stack);
                return Err(Errno::Inval);
            }
            let mut context = self.context;
            context.regs[0] = 0;
            context.sp = stack;
            if flags & CLONE_SETTLS != 0 {
                context.tpidr_el0 = tls;
            }
            let tid = match self
                .service
                .thread_clone(self.pid, flags, tls, stack, child_tid, context)
            {
                Ok(tid) => tid,
                Err(error) => {
                    rkos_log::logln!("proc: thread clone rejected ({:?})", error);
                    return Err(error);
                }
            };
            if flags & CLONE_PARENT_SETTID != 0 && parent_tid != 0 {
                if space
                    .write_bytes(parent_tid, &(tid as i32).to_le_bytes())
                    .is_err()
                {
                    self.service.detach_thread(tid);
                    return Err(Errno::Fault);
                }
            }
            if flags & CLONE_CHILD_SETTID != 0 && child_tid != 0 {
                if space
                    .write_bytes(child_tid, &(tid as i32).to_le_bytes())
                    .is_err()
                {
                    self.service.detach_thread(tid);
                    return Err(Errno::Fault);
                }
            }
            rkos_log::logln!(
                "proc: thread pid {} -> tid {} (tgid {}, stack {:#x}, ctid {:#x})",
                self.pid,
                tid,
                self.service.tgid_of(tid),
                stack,
                child_tid
            );
            return Ok(tid as u64);
        }
        if flags & CLONE_VM != 0 {
            rkos_log::logln!("proc: clone: CLONE_VM without CLONE_THREAD not supported");
            return Err(Errno::NoSys);
        }
        if stack != 0 {
            rkos_log::logln!("proc: clone: child stack not supported (fork semantics only)");
            return Err(Errno::NoSys);
        }
        let child_space = match UserSpace::fork_from(space) {
            Ok(child) => child,
            Err(error) => {
                rkos_log::logln!("proc: fork address space clone failed ({:?})", error);
                return Err(error.errno());
            }
        };
        let mut context = self.context;
        // The child returns from the same `svc` with `x0 = 0`.
        context.regs[0] = 0;
        if flags & CLONE_SETTLS != 0 {
            context.tpidr_el0 = tls;
        }
        let child = match self
            .service
            .fork_child(self.pid, flags, tls, child_space, context)
        {
            Ok(child) => child,
            Err(error) => {
                rkos_log::logln!("proc: fork process table rejected the child ({:?})", error);
                return Err(error);
            }
        };
        if flags & CLONE_PARENT_SETTID != 0 && parent_tid != 0 {
            if space
                .write_bytes(parent_tid, &(child as i32).to_le_bytes())
                .is_err()
            {
                self.service.discard(child);
                return Err(Errno::Fault);
            }
        }
        let _ = child_tid;
        if flags & CLONE_CHILD_SETTID != 0 {
            rkos_log::logln!("proc: fork CLONE_CHILD_SETTID ignored");
        }
        rkos_log::logln!(
            "proc: fork pid {} -> {} (space clone, child starts on wait)",
            self.pid,
            child
        );
        Ok(child as u64)
    }

    /// Finish a dead child: clear `CLONE_CHILD_CLEARTID`, wake the joiner and
    /// remove threads (they are joined via futex, never `wait4`).
    fn finish_child(&mut self, child: rkos_proc::Pid, result: &RunResult, space: UserSpace) {
        let (tgid, ctid) = self.service.thread_info(child).unwrap_or((child, 0));
        if ctid != 0 {
            let _ = space.write_bytes(ctid, &0u32.to_le_bytes());
        }
        if result.exited {
            let _ = self.service.exit_child(child, result.code);
        } else {
            let _ = self.service.kill_child(child);
        }
        if ctid != 0 {
            self.service.wake_futex(ctid, usize::MAX, true, tgid);
        }
        // Return the (shared) address space to the thread group *before* the
        // thread slot disappears.
        self.service.put_space(child, space);
        if tgid != child {
            self.service.detach_thread(child);
        }
        rkos_log::logln!(
            "proc: pid {} {} (code {})",
            child,
            if result.exited { "exited" } else { "crashed" },
            result.code
        );
    }

    /// Diagnostic for the resume-after-block/quantum path.
    ///
    /// The stale-argument signature (`x0 == x2 >= 64`: a previous read result
    /// reused as the fd argument) is always reported as one warning line, so a
    /// regression stays visible without any build flag. The verbose per-PID
    /// resume trace is compiled only with `--features fd-trace`.
    fn log_resume(&mut self, pid: rkos_proc::Pid, space: &UserSpace, context: &UserContext) {
        if context.regs[0] == context.regs[2] && context.regs[0] >= 64 {
            let mut word = [0u8; 4];
            let svc_pc = space
                .read_bytes(context.pc, &mut word)
                .map(|_| u32::from_le_bytes(word) == 0xd400_0001)
                .unwrap_or(false);
            rkos_log::logln!(
                "proc: WARN stale syscall args pid={} pc={:#x} x0={:#x} x1={:#x} x2={:#x} svc_pc={}",
                pid,
                context.pc,
                context.regs[0],
                context.regs[1],
                context.regs[2],
                svc_pc
            );
            return;
        }
        #[cfg(feature = "fd-trace")]
        {
            let mut word = [0u8; 4];
            let svc_pc = space
                .read_bytes(context.pc, &mut word)
                .map(|_| u32::from_le_bytes(word) == 0xd400_0001)
                .unwrap_or(false);
            let slot = (pid as usize) & 63;
            let now = crate::timer::now_ms();
            if now.saturating_sub(self.devices.resume_log_ms[slot]) >= 1000 {
                self.devices.resume_log_ms[slot] = now;
                rkos_log::logln!(
                    "proc: resume pid={} pc={:#x} x0={:#x} x1={:#x} x2={:#x} x3={:#x} svc_pc={}",
                    pid,
                    context.pc,
                    context.regs[0],
                    context.regs[1],
                    context.regs[2],
                    context.regs[3],
                    svc_pc
                );
            }
        }
    }

    /// Run one child until it exits, faults or blocks. Restores the parent
    /// handler state and returns the child's (possibly updated) space.
    fn run_child(
        &mut self,
        child: rkos_proc::Pid,
        mut child_space: UserSpace,
        child_context: UserContext,
    ) -> (RunResult, UserSpace) {
        let saved_pid = self.pid;
        let saved_brk = self.brk;
        let saved_hint = self.mmap_hint;
        let saved_context = self.context;
        let saved_exec = self.pending_exec.take();
        let saved_devices = (
            self.devices.fb_writable,
            self.devices.fb_open,
            self.devices.fb_map,
            self.devices.input_open,
            self.devices.input_nonblock,
        );
        self.pid = child;
        self.brk = self.service.brk(child);
        self.mmap_hint = self.service.mmap_hint(child);
        self.context = child_context;
        self.devices.fb_writable = false;
        self.devices.fb_open = false;
        self.devices.fb_map = None;
        self.devices.input_open = false;
        self.devices.input_nonblock = false;
        self.devices.blocked = false;
        self.slice_syscalls = 0;
        self.quantum_yield = false;
        self.active.push(child);
        let now = crate::timer::now_ms();
        let slot = (child as usize) & 63;
        if now.saturating_sub(self.devices.run_log_ms[slot]) >= 1000 {
            self.devices.run_log_ms[slot] = now;
            rkos_log::logln!("proc: run pid {}", child);
        }
        self.log_resume(child, &child_space, &child_context);
        let result = run_until_exit(&mut child_space, &child_context, self);
        self.active.pop();
        if result.is_blocked() && !self.quantum_yield {
            // A blocking syscall: the saved frame points after the SVC, so
            // re-execute it on resume (idempotent poll/sleep).
            if let Some((fd, _, count, Ok(read))) = self.last_read {
                if read > 0 {
                    rkos_log::logln!(
                        "proc: WARN read retry pid={} fd={} count={} ret={}",
                        child,
                        fd,
                        count,
                        read
                    );
                }
            }
            let mut resume = self.service.context(child).unwrap_or(child_context);
            #[cfg(feature = "fd-trace")]
            let old_pc = resume.pc;
            if let Some(pc) = rkos_usermode::blocked_resume_pc(resume.pc, self.quantum_yield) {
                resume.pc = pc;
            }
            self.service.restore_saved_args(child, &mut resume);
            self.service.set_context(child, resume);
            #[cfg(feature = "fd-trace")]
            {
                let slot = (child as usize) & 63;
                let now = crate::timer::now_ms();
                if now.saturating_sub(self.devices.rewind_log_ms[slot]) >= 1000 {
                    self.devices.rewind_log_ms[slot] = now;
                    rkos_log::logln!(
                        "proc: rewind pid={} pc={:#x}->{:#x} quantum={}",
                        child,
                        old_pc,
                        resume.pc,
                        self.quantum_yield
                    );
                }
            }
            let now = crate::timer::now_ms();
            if now.saturating_sub(self.devices.last_block_log_ms) >= 1000 {
                self.devices.last_block_log_ms = now;
                rkos_log::logln!("proc: pid {} blocked", child);
            }
        }
        self.devices.fb_writable = saved_devices.0;
        self.devices.fb_open = saved_devices.1;
        self.devices.fb_map = saved_devices.2;
        self.devices.input_open = saved_devices.3;
        self.devices.input_nonblock = saved_devices.4;
        self.devices.blocked = false;
        self.pid = saved_pid;
        self.brk = saved_brk;
        self.mmap_hint = saved_hint;
        self.context = saved_context;
        self.pending_exec = saved_exec;
        (result, child_space)
    }

    /// Give runnable children one scheduling slice. Called when the current
    /// process blocks in `poll`/`sleep`; returns `true` if a child ran.
    fn run_runnable(&mut self) -> bool {
        // Wake futex/blocked waiters whose timeout elapsed.
        let now = crate::timer::now_ms();
        self.service.wake_expired(now);
        self.devices.poll_net(now);
        // Global run queue: processes *and* threads (a thread of a parked
        // main thread must still run to wake it).
        let mut children = self.service.runnable_processes(self.pid);
        children.retain(|pid| !self.active.contains(pid));
        if children.is_empty() {
            return false;
        }
        // Round-robin: start after the child that ran last, so terminal and
        // settings alternate instead of the first one starving the rest.
        if let Some(last) = self.service.last_scheduled() {
            if let Some(index) = children.iter().position(|pid| *pid == last) {
                let shift = (index + 1) % children.len();
                children.rotate_left(shift);
            }
        }
        // Once per second: which children are in the run queue at all. This
        // proves that pids 5/6 are scheduled, not silently dropped.
        let now = crate::timer::now_ms();
        if now.saturating_sub(self.devices.queue_log_ms) >= 1000 {
            self.devices.queue_log_ms = now;
            rkos_log::log!("proc: run queue [");
            for (index, pid) in children.iter().enumerate() {
                if index > 0 {
                    rkos_log::log!(",");
                }
                rkos_log::log!("{}", pid);
            }
            rkos_log::logln!("]");
        }
        let mut ran = false;
        for child in children.into_iter().take(SLICE_BUDGET) {
            let Some((space, context)) = self.service.take_runtime(child) else {
                continue;
            };
            let (result, space) = self.run_child(child, space, context);
            self.service.set_last_scheduled(child);
            if result.is_blocked() {
                // Parked, but the next child still gets its slice.
                let _ = self.service.put_space(child, space);
            } else {
                self.finish_child(child, &result, space);
            }
            ran = true;
        }
        ran
    }

    /// `wait4(2)`: reap a zombie; if a child has not run yet, run it now
    /// (sequentially) and then reap it. `WNOHANG` never runs a child.
    fn wait4_process(&mut self, space: &mut UserSpace, call: &Syscall) -> SyscallResult {
        let which = call.args.a0 as i32;
        let status_ptr = call.args.a1;
        let options = call.args.a2 as i32;

        loop {
            match self.service.reap(self.pid, which, options) {
                Ok(Some((child, status))) => {
                    self.service.forget(child);
                    if status_ptr != 0 {
                        if space
                            .write_bytes(status_ptr, &status.to_le_bytes())
                            .is_err()
                        {
                            return Err(Errno::Fault);
                        }
                    }
                    rkos_log::logln!(
                        "proc: wait4 pid {} reaped child {} (status {:#x})",
                        self.pid,
                        child,
                        status
                    );
                    return Ok(child as u64);
                }
                Ok(None) => {
                    if options & 1 != 0 {
                        return Ok(0);
                    }
                    let Some(child) = self.service.next_child(self.pid, which) else {
                        return Err(Errno::Child);
                    };
                    let Some((child_space, child_context)) = self.service.take_runtime(child)
                    else {
                        return Err(Errno::Child);
                    };
                    let (result, child_space) = self.run_child(child, child_space, child_context);
                    if result.exited {
                        let _ = self.service.exit_child(child, result.code);
                    } else if result.is_blocked() {
                        // Keep the runtime for the next scheduling turn.
                    } else {
                        let _ = self.service.kill_child(child);
                    }
                    self.service.put_space(child, child_space);
                    if result.is_blocked() {
                        // The child is parked (socket/sleep). Wait for its
                        // exit instead of returning a bogus wait4 result; the
                        // parent is woken by exit_child/wake_socket.
                        let context = self.context;
                        self.service.block_current(
                            self.pid,
                            crate::process_api::BlockReason::Wait,
                            None,
                            context,
                        );
                        self.devices.blocked = true;
                        return Ok(0);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn unlinkat(&mut self, space: &mut UserSpace, call: &Syscall) -> SyscallResult {
        let dirfd = call.args.a0 as i32;
        if dirfd != AT_FDCWD {
            return if dirfd < 0 { Err(Errno::BadF) } else { Err(Errno::NotSupp) };
        }
        let path = Self::read_path(space, call.args.a1)?;
        if path.is_empty() { return Err(Errno::NoEnt); }
        let path = self.service.resolve_path(self.pid, &path);
        let _dir = call.args.a2 & 0x200 != 0; // AT_REMOVEDIR; VFS removes files and empty dirs
        self.files.vfs().remove(&path).map(|_| 0)
    }

    fn renameat(&mut self, space: &mut UserSpace, call: &Syscall) -> SyscallResult {
        let oldfd = call.args.a0 as i32;
        let newfd = call.args.a2 as i32;
        if oldfd != AT_FDCWD || newfd != AT_FDCWD {
            return if oldfd < 0 || newfd < 0 { Err(Errno::BadF) } else { Err(Errno::NotSupp) };
        }
        if call.number == NR::renameat2 && call.args.a4 != 0 {
            return Err(Errno::Inval);
        }
        let from = Self::read_path(space, call.args.a1)?;
        let to = Self::read_path(space, call.args.a3)?;
        if from.is_empty() || to.is_empty() { return Err(Errno::NoEnt); }
        let from = self.service.resolve_path(self.pid, &from);
        let to = self.service.resolve_path(self.pid, &to);
        self.files.vfs().rename(&from, &to).map(|_| 0)
    }

    fn execve(&mut self, space: &mut UserSpace, call: &Syscall) -> SyscallResult {
        let path = Self::read_path(space, call.args.a0)?;
        if path.is_empty() {
            return Err(Errno::NoEnt);
        }
        let data = match self.files.vfs().read_file(&path) {
            Ok(data) => data,
            Err(error) => {
                rkos_log::logln!("proc: execve({}) failed: not found ({:?})", path, error);
                return Err(Errno::NoEnt);
            }
        };
        let mut argv = Self::read_strings(space, call.args.a1, 16)?;
        let envp = Self::read_strings(space, call.args.a2, 16)?;
        if argv.is_empty() {
            argv.push(path.clone());
        }
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let envp_refs: Vec<&str> = envp.iter().map(String::as_str).collect();

        let mut new_space = match UserSpace::new() {
            Ok(space) => space,
            Err(error) => {
                rkos_log::logln!("proc: execve({}) failed: address space {:?}", path, error);
                return Err(error.errno());
            }
        };
        let image = match rkos_usermode::elf::load(&mut new_space, &data) {
            Ok(image) => image,
            Err(error) => {
                let magic = data.get(..4).unwrap_or(b"????");
                rkos_log::logln!(
                    "proc: execve({}) failed: load {:?} (len={}, magic={:02x?})",
                    path,
                    error,
                    data.len(),
                    magic
                );
                return Err(Errno::NoExec);
            }
        };
        let sp = rkos_usermode::stack::setup(
            &mut new_space,
            Some(&image),
            &argv_refs,
            &envp_refs,
            STACK_SIZE,
        )?;
        let _ = new_space.set_brk_window(USER_BRK_BASE, USER_BRK_LIMIT);
        // SAFETY: EL1, MMU on, single CPU. The outer Activation guard still
        // remembers the kernel TTBR0 and restores it when the process exits.
        if let Err(error) = unsafe { new_space.install() } {
            rkos_log::logln!("proc: execve({}) failed: install {:?}", path, error);
            return Err(error.errno());
        }
        rkos_log::logln!(
            "proc: execve {} (entry={:#x}, sp={:#x}, pid {})",
            path,
            image.entry,
            sp,
            self.pid
        );
        *space = new_space;
        self.brk = USER_BRK_BASE;
        self.mmap_hint = USER_MMAP_BASE;
        self.devices.fb_map = None;
        self.pending_exec = Some(ExecContext {
            entry: image.entry,
            sp,
            tpidr_el0: 0,
        });
        Ok(0)
    }
}

impl SyscallHandler for KernelHandler<'_> {
    fn syscall(&mut self, call: Syscall, space: &mut UserSpace) -> SyscallResult {
        self.service.set_saved_args(
            self.pid,
            [call.args.a0, call.args.a1, call.args.a2, call.args.a3, call.args.a4, call.args.a5],
        );
        self.last_read = None;
        // Working directory syscalls (per process, in the process service).
        match call.number {
            NR::chdir => {
                let path = Self::read_path(space, call.args.a0)?;
                let resolved = self.service.resolve_path(self.pid, &path);
                match self.files.vfs().stat(&resolved) {
                    Ok(stat) if stat.is_dir => {
                        rkos_log::logln!("proc: chdir pid {} -> {}", self.pid, resolved);
                        self.service.set_cwd(self.pid, resolved);
                        return Ok(0);
                    }
                    Ok(_) => return Err(Errno::NotDir),
                    Err(_) => return Err(Errno::NoEnt),
                }
            }
            NR::getcwd => {
                let cwd = String::from(self.service.cwd(self.pid));
                let mut bytes = cwd.into_bytes();
                bytes.push(0);
                if call.args.a1 < bytes.len() as u64 {
                    return Err(Errno::Range);
                }
                space
                    .write_bytes(call.args.a0, &bytes)
                    .map_err(|_| Errno::Fault)?;
                return Ok(bytes.len() as u64);
            }
            NR::newfstatat => {
                // Path-based `stat`: the syscall crate cannot resolve `..` and
                // the process cwd, so the kernel resolves the path and writes
                // the arm64 `struct stat`. Without this every `stat` from
                // userland failed with ENOSYS and apps saw all entries as
                // non-directories (the files app could not descend).
                if call.args.a0 as i32 != AT_FDCWD {
                    return Err(Errno::NotSupp);
                }
                let path = Self::read_path(space, call.args.a1)?;
                let resolved = self.service.resolve_path(self.pid, &path);
                let stat = self.files.vfs().stat(&resolved)?;
                return rkos_syscalls::misc::write_stat(space, call.args.a2, &stat);
            }
            NR::mkdirat => {
                // Like `newfstatat`: resolve the path against the process cwd
                // before the generic dispatcher sees it. Without this every
                // `mkdir` from userland returned ENOSYS, so the settings app
                // could not create `/tmp/rkos` before its first save.
                if call.args.a0 as i32 != AT_FDCWD {
                    return Err(Errno::NotSupp);
                }
                let path = Self::read_path(space, call.args.a1)?;
                let resolved = self.service.resolve_path(self.pid, &path);
                self.files.vfs().mkdir(&resolved, call.args.a2 as u32)?;
                return Ok(0);
            }
            _ => {}
        }
        // Phase B devices first; they own their pseudo descriptors.
        match call.number {
            NR::openat => {
                let dirfd = call.args.a0 as i32;
                if let Ok(path) = Self::read_path(space, call.args.a1) {
                    let resolved = if dirfd == AT_FDCWD {
                        self.service.resolve_path(self.pid, &path)
                    } else {
                        path.clone()
                    };
                    if let Some(result) =
                        self.devices.open(resolved.as_bytes(), call.args.a2 as u32)
                    {
                        #[cfg(feature = "fd-trace")]
                        if let Ok(fd) = result {
                            rkos_log::logln!(
                                "proc: open pid={} fd={} path={} (device)",
                                self.pid,
                                fd,
                                resolved
                            );
                        }
                        return result;
                    }
                    if dirfd == AT_FDCWD {
                        return match self.files.open(
                            &resolved,
                            call.args.a2 as u32,
                            call.args.a3 as u32,
                        ) {
                            Ok(fd) => {
                                #[cfg(feature = "fd-trace")]
                                rkos_log::logln!(
                                    "proc: open pid={} fd={} path={}",
                                    self.pid,
                                    fd,
                                    resolved
                                );
                                Ok(fd as u64)
                            }
                            Err(error) => Err(error),
                        };
                    }
                }
            }
            NR::close => {
                if let Some(result) = self.devices.close(call.args.a0) {
                    #[cfg(feature = "fd-trace")]
                    rkos_log::logln!(
                        "proc: close pid={} fd={} device result={:?}",
                        self.pid,
                        call.args.a0 as i32,
                        result
                    );
                    return result;
                }
            }
            NR::write => {
                if let Some(result) =
                    self.devices
                        .write(space, call.args.a0, call.args.a1, call.args.a2)
                {
                    return result;
                }
            }
            NR::read => {
                #[cfg(feature = "fd-trace")]
                {
                    let fd = call.args.a0 as i32;
                    let count = call.args.a2;
                    // Surface/input events are 8-byte reads on fd 1000-1002.
                    // They dominate the serial log and are not file I/O; skip
                    // them, but keep file reads and the stale `fd=4096`
                    // signature (which must stay visible).
                    let pseudo = fd == FB0_FD as i32
                        || fd == INPUT0_FD as i32
                        || fd == SND0_FD as i32;
                    if count >= 64 && !pseudo {
                        rkos_log::logln!(
                            "proc: read pid={} fd={} count={} pc={:#x}",
                            self.pid,
                            fd,
                            count,
                            self.context.pc
                        );
                    }
                }
                if let Some(result) =
                    self.devices
                        .read(space, call.args.a0, call.args.a1, call.args.a2)
                {
                    return result;
                }
            }
            NR::ioctl => {
                if let Some(result) =
                    self.devices
                        .ioctl(space, call.args.a0, call.args.a1, call.args.a2)
                {
                    return result;
                }
            }
            NR::mmap => {
                if let Some(result) = self.devices.mmap(space, &call) {
                    return result;
                }
                // File-backed mmap (memfd, future devices): ask the file table
                // for its physical window and install it. Anonymous mappings
                // (fd = -1 or MAP_ANONYMOUS) keep the kernel's bump path.
                let anonymous =
                    call.args.a4 == u64::MAX as u64 || call.args.a3 & devices::MAP_ANONYMOUS != 0;
                if !anonymous {
                    if let Some(result) = self.file_mmap(space, &call) {
                        return result;
                    }
                }
            }
            NR::munmap => {
                let Some(end) = call.args.a0.checked_add(call.args.a1) else {
                    return Err(Errno::Inval);
                };
                let start = call.args.a0 & !(PAGE_SIZE - 1);
                let Some(end) = page_up(end) else {
                    return Err(Errno::Inval);
                };
                if end > start {
                    if let Some(result) = self.devices.munmap(space, start, end - start) {
                        return result;
                    }
                    let _ = space.unmap(start, end - start);
                }
                return Ok(0);
            }
            NR::reboot => {
                // `reboot(2)`: a private rkos command from PID 1 asks for a
                // userland soft restart; the boot runner performs the
                // teardown after PID 1 exits (no PSCI, no kernel reboot).
                // Everything else keeps the Linux meaning: hard system reset.
                // Magic numbers are not enforced; this is a single-user OS.
                if call.args.a2 == rkos_abi::RK_REBOOT_CMD_USERLAND_RESTART
                    && self.pid == rkos_proc::PID_INIT
                {
                    rkos_log::logln!("proc: userland restart requested by pid {}", self.pid);
                    self.service.request_userland_restart();
                    return Ok(0);
                }
                rkos_log::logln!("proc: reboot requested by pid {}", self.pid);
                crate::watchdog::psci_system_reset();
                crate::kprintln!("proc: PSCI SYSTEM_RESET nicht unterstuetzt, halt");
                crate::arch::halt()
            }
            NR::kill => {
                // `kill(pid, 0)` is the only supported form: a liveness probe
                // (the desktop sweeps surface clients after an app dies).
                // Signal delivery is not implemented yet.
                let pid = call.args.a0 as i32;
                let signal = call.args.a1 as i32;
                if signal != 0 {
                    return Err(Errno::NoSys);
                }
                if pid <= 0 {
                    return Err(Errno::Inval);
                }
                return if self.service.is_alive(pid as rkos_proc::Pid) {
                    Ok(0)
                } else {
                    Err(Errno::Srch)
                };
            }
            NR::unlinkat => return self.unlinkat(space, &call),
            NR::renameat | NR::renameat2 => return self.renameat(space, &call),
            NR::execve => return self.execve(space, &call),
            NR::clone => return self.clone_process(space, &call),
            NR::wait4 => return self.wait4_process(space, &call),
            _ => {}
        }
        // The platform-independent syscall crate handles the rest.
        if let Some(result) = self.memory_syscall(call, space) {
            return result;
        }
        if call.number == NR::sched_yield {
            if self.pid != rkos_proc::PID_INIT {
                self.quantum_yield = true;
                self.devices.blocked = true;
            }
            return Ok(0);
        }
        if call.number == NR::ppoll {
            if let Some(result) = self.devices.poll(space, call.args.a0, call.args.a1) {
                return result;
            }
            // Give runnable children (terminal/apps) one slice, then report
            // "no events"; the DE polls with a timeout and loops.
            let _ = self.run_runnable();
            let timeout = Self::read_timespec_ms(space, call.args.a2);
            // A zero timeout is a readiness probe (no blocking, not even a
            // yield): musl sanitises the standard fds this way at startup.
            if timeout != Some(0) && self.pid != rkos_proc::PID_INIT {
                // Park on the poll deadline; a peer `sendmsg` wakes us via the
                // same socket queue, the rewound `ppoll` re-checks readiness.
                let deadline = timeout
                    .filter(|ms| *ms > 0)
                    .map(|ms| crate::timer::now_ms().saturating_add(ms))
                    .or(Some(crate::timer::now_ms().saturating_add(50)));
                self.service.block_socket(self.pid, -1, deadline);
                self.devices.blocked = true;
            }
            return Ok(0);
        }
        if call.number == NR::nanosleep || call.number == NR::clock_nanosleep {
            let _ = self.run_runnable();
            let pointer = if call.number == NR::nanosleep {
                call.args.a0
            } else {
                call.args.a2
            };
            let millis = Self::read_timespec_ms(space, pointer).unwrap_or(0);
            // Sleeping for zero time is a no-op, not a block.
            if millis > 0 {
                let now = crate::timer::now_ms();
                if self.service.take_sleep_done(self.pid, now) {
                    return Ok(0);
                }
                let deadline = now.saturating_add(millis);
                self.service.block_sleep(self.pid, deadline);
                crate::timer::set_wake_deadline(Some(deadline));
                self.devices.blocked = true;
                return Ok(0);
            }
        }
        let mut brk = self.brk;
        let mut hint = self.mmap_hint;
        let mut process = self.service.process_api(self.pid);
        let result;
        {
            let mut console = ConsoleProxy { console: &self.console };
            let mut context = rkos_syscalls::SyscallCtx::new(
                space,
                self.files,
                &mut console,
                &mut process,
                &mut brk,
                &mut hint,
                crate::timer::now_ms(),
            )
            .with_clock(&KERNEL_CLOCK);
            result = rkos_syscalls::dispatch(&mut context, call.number, &call.args);
        }
        if let Err(error) = result {
            if matches!(call.number, NR::memfd_create | NR::ftruncate) {
                rkos_log::logln!("proc: syscall {} failed: {:?}", call.number, error);
            }
        }
        #[cfg(feature = "fd-trace")]
        if call.number == NR::close {
            rkos_log::logln!(
                "proc: close pid={} fd={} result={:?}",
                self.pid,
                call.args.a0 as i32,
                result
            );
        }
        self.brk = brk;
        self.mmap_hint = hint;
        self.service.set_brk(self.pid, brk);
        self.service.set_mmap_hint(self.pid, hint);
        if call.number == NR::read {
            self.last_read = Some((call.args.a0, call.args.a1, call.args.a2, result));
        }
        // `futex(FUTEX_WAIT)` parked the thread; the runner leaves EL0 and
        // resumes after the syscall (x0 set by the futex code, no rewind).
        if self.service.take_block_request() && self.pid != rkos_proc::PID_INIT {
            self.quantum_yield = true;
            self.devices.blocked = true;
        }
        // An empty socket: park instead of spinning; the peer's `sendmsg`
        // wakes us and the rewound `recvmsg` retries.
        let net_read = matches!(call.number, NR::read | NR::readv)
            && self.files.is_net_socket(call.args.a0 as i32);
        if matches!(result, Err(Errno::Again))
            && self.pid != rkos_proc::PID_INIT
            && (matches!(call.number, NR::recvmsg | NR::recvfrom) || net_read)
        {
            let deadline = Some(crate::timer::now_ms().saturating_add(50));
            self.service
                .block_socket(self.pid, call.args.a0 as i32, deadline);
            self.service.log_futex(format_args!(
                "proc: socket wait fd={} (recvmsg)",
                call.args.a0 as i32
            ));
            self.devices.blocked = true;
        }
        // A peer wrote: wake every socket waiter so its `recvmsg` retries.
        if matches!(call.number, NR::sendmsg | NR::sendto) && result.is_ok() {
            let woken = self.service.wake_socket();
            if woken > 0 {
                self.service
                    .log_futex(format_args!("proc: socket wake n={}", woken));
            }
        }
        // Cooperative quantum: leave the CPU after a round of syscalls without
        // re-executing the last one.
        self.slice_syscalls = self.slice_syscalls.saturating_add(1);
        if self.pid != rkos_proc::PID_INIT && self.slice_syscalls >= SYSCALL_QUANTUM {
            // A futex/fork wait may already have stored its own resume value
            // ("x0 set by the futex code"); only the plain quantum yield needs
            // the syscall result patched in.
            let plain_yield = !self.quantum_yield;
            self.quantum_yield = true;
            self.devices.blocked = true;
            if plain_yield {
                // The runner leaves EL0 without restoring the exception frame
                // for a blocked child, and the stored resume context is the
                // one from before the syscall. Without writing x0 here the
                // process resumes with its first argument as the return value
                // - a `read(fd, ..)` then reports `fd` bytes read and
                // silently drops the rest of the file.
                let mut resume = self.context;
                resume.regs[0] = match result {
                    Ok(value) => value,
                    Err(error) => error.neg() as u64,
                };
                self.service.set_context(self.pid, resume);
            }
        }
        result
    }

    fn set_context(&mut self, context: UserContext) {
        self.context = context;
        self.service.set_context(self.pid, context);
    }

    fn on_fault(&mut self, _esr: u64, far: u64, elr: u64, kind: &'static str) {
        rkos_log::logln!(
            "proc: pid {} crashed: {} far={:#x} elr={:#x}",
            self.pid,
            kind,
            far,
            elr
        );
    }

    fn take_block(&mut self) -> bool {
        let blocked = self.devices.blocked;
        self.devices.blocked = false;
        blocked
    }

    fn take_exec(&mut self) -> Option<ExecContext> {
        self.pending_exec.take()
    }
}

impl KernelHandler<'_> {
    /// Map a `FileTable` physical window (memfd, device) into the process.
    fn file_mmap(&mut self, space: &mut UserSpace, call: &Syscall) -> Option<SyscallResult> {
        let fd = call.args.a4 as i32;
        if fd < 0 {
            return None;
        }
        let info = match self.files.mmap(fd, call.args.a5) {
            Ok(info) => info,
            Err(Errno::NotSupp) | Err(Errno::NoSys) => {
                return Some(Err(Errno::NotSupp));
            }
            Err(error) => {
                rkos_log::logln!("proc: file_mmap fd={} mmap_info failed: {:?}", fd, error);
                return Some(Err(error));
            }
        };
        let requested = call.args.a1;
        let Some(size) = page_up(requested) else {
            return Some(Err(Errno::Inval));
        };
        let Some(memfd_pages) = page_up(info.len) else {
            return Some(Err(Errno::Inval));
        };
        if size == 0 {
            rkos_log::logln!(
                "proc: mmap failed: requested={:#x} memfd={:#x} (zero length)",
                requested,
                info.len
            );
            return Some(Err(Errno::Inval));
        }
        // Page-round both lengths. If the request exceeds the memfd only by
        // the final partial page, map the existing memfd pages; a request
        // beyond the whole memfd is a real EINVAL with context.
        let map_size = size.min(memfd_pages);
        if map_size < requested {
            rkos_log::logln_level!(
                rkos_log::LEVEL_ERR,
                "proc",
                "proc: mmap failed: requested={:#x} memfd={:#x}",
                requested,
                info.len
            );
            return Some(Err(Errno::Inval));
        }
        let size = map_size;
        let address = self.mmap_hint & !(PAGE_SIZE - 1);
        let Some(end) = address.checked_add(size) else {
            return Some(Err(Errno::NoMem));
        };
        if end > USER_MMAP_END || end > USER_MAX {
            return Some(Err(Errno::NoMem));
        }
        if let Err(error) = space.map_phys(address, info.phys, size, call.args.a2) {
            rkos_log::logln!(
                "proc: file_mmap fd={} va={:#x} size={:#x} phys={:#x} failed: {:?}",
                fd,
                address,
                size,
                info.phys,
                error
            );
            return Some(Err(Errno::NoMem));
        }
        self.mmap_hint = end;
        rkos_log::logln!("proc: mmap ok va={:#x} len={:#x} fd={}", address, size, fd);
        let heap = crate::heap::stats();
        rkos_log::logln!(
            "heap: used={} KiB cap={} KiB",
            heap.used / 1024,
            heap.total / 1024
        );
        Some(Ok(address))
    }

    fn memory_syscall(&mut self, call: Syscall, space: &mut UserSpace) -> Option<SyscallResult> {
        match call.number {
            NR::brk => {
                self.brk = space.brk(call.args.a0);
                Some(Ok(self.brk))
            }
            NR::mmap => {
                let Some(size) = page_up(call.args.a1) else {
                    return Some(Err(Errno::Inval));
                };
                if size == 0 {
                    return Some(Err(Errno::Inval));
                }
                let fixed = call.args.a3 & MAP_FIXED != 0 && call.args.a0 != 0;
                let mut address = if fixed {
                    call.args.a0 & !(PAGE_SIZE - 1)
                } else {
                    self.mmap_hint & !(PAGE_SIZE - 1)
                };
                // Threads of one TGID share the bump cursor; another thread may
                // already have mapped the same hint. Walk forward until a free
                // range is found (fixed mappings never move).
                let mut mapped = false;
                for _ in 0..64 {
                    let Some(end) = address.checked_add(size) else {
                        break;
                    };
                    // Fixed mappings may live in the brk window (static-PIE
                    // binaries like BusyBox map their load segments at
                    // 0x2000_0000); only a real collision or the mmap limit
                    // rejects them. Non-fixed mappings keep the heap window.
                    if (!fixed && address < USER_BRK_LIMIT) || end > USER_MMAP_END || end > USER_MAX {
                        break;
                    }
                    if space.map(address, size, MapFlags::USER_RW).is_ok() {
                        self.mmap_hint = end;
                        self.service.set_mmap_hint(self.pid, end);
                        mapped = true;
                        break;
                    }
                    if fixed {
                        break;
                    }
                    address = address.saturating_add(PAGE_SIZE);
                }
                if !mapped {
                    let end = address.saturating_add(size);
                    let reason = if end > USER_MMAP_END || end > USER_MAX {
                        "range: mmap limit"
                    } else if !fixed && address < USER_BRK_LIMIT {
                        "range: brk window"
                    } else if fixed {
                        "address in use (MAP_FIXED)"
                    } else {
                        "address in use"
                    };
                    rkos_log::logln_level!(
                        rkos_log::LEVEL_ERR,
                        "proc",
                        "mmap failed: addr={:#x} size={:#x} ({})",
                        address,
                        size,
                        reason
                    );
                    return Some(Err(if fixed { Errno::Already } else { Errno::NoMem }));
                }
                Some(Ok(address))
            }
            NR::munmap => {
                let Some(end) = call.args.a0.checked_add(call.args.a1) else {
                    return Some(Err(Errno::Inval));
                };
                let start = call.args.a0 & !(PAGE_SIZE - 1);
                let Some(end) = page_up(end) else {
                    return Some(Err(Errno::Inval));
                };
                if end > start {
                    let _ = space.unmap(start, end - start);
                }
                Some(Ok(0))
            }
            // RELRO is not enforced yet: keep the pages writable.
            NR::mprotect => Some(Ok(0)),
            NR::mremap => {
                let old = call.args.a0;
                let old_size = page_up(call.args.a1).unwrap_or(0);
                let new_size = page_up(call.args.a2).unwrap_or(0);
                if new_size <= old_size || call.args.a3 & MREMAP_MAYMOVE == 0 {
                    return Some(Err(Errno::NoMem));
                }
                let target = self.mmap_hint;
                let Some(end) = target.checked_add(new_size) else {
                    return Some(Err(Errno::NoMem));
                };
                if end > USER_MMAP_END {
                    return Some(Err(Errno::NoMem));
                }
                if space.map(target, new_size, MapFlags::USER_RW).is_err() {
                    return Some(Err(Errno::NoMem));
                }
                copy_user(space, old, target, old_size);
                let _ = space.unmap(old & !(PAGE_SIZE - 1), old_size);
                self.mmap_hint = end;
                Some(Ok(target))
            }
            _ => None,
        }
    }
}

fn copy_user(space: &UserSpace, source: u64, destination: u64, len: u64) {
    let mut offset = 0u64;
    let mut buffer = [0u8; PAGE_SIZE as usize];
    while offset < len {
        let n = core::cmp::min(len - offset, PAGE_SIZE) as usize;
        if space.read_bytes(source + offset, &mut buffer[..n]).is_err() {
            return;
        }
        if space
            .write_bytes(destination + offset, &buffer[..n])
            .is_err()
        {
            return;
        }
        offset += n as u64;
    }
}

// Silence the unused import if the build configuration changes.
const _: fn() = || {
    let _: Option<MapError> = None;
};
