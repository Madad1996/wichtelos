//! Basic syscalls: I/O, process identity, time, `uname`/`sysinfo`, randomness,
//! futex, TTY ioctls, descriptor plumbing and a minimal signal layer.
//!
//! Everything here only uses the traits from `rkos-linux-abi`; no allocation
//! and no panics. Buffers are small stack scratch arrays, long copies are
//! chunked.
//!
//! # Deliberate simplifications (documented, not hidden)
//!
//! * `pipe2` returns [`Errno::NoSys`]: [`rkos_linux_abi::FileTable`] has no
//!   `pipe` method yet. The VFS crate must grow one before this can work.
//! * `rt_sigaction`/`rt_sigprocmask` store the flags/mask in module-static
//!   atomics (there is no per-process signal state in the ABI traits) and
//!   `rt_sigreturn` returns 0. No signal is ever delivered, so this is enough
//!   for libc startup code but not for real signal handling.
//! * `prlimit64` tracks no limits; it reports `RLIM_INFINITY` for both limits
//!   when the caller asks for the old values (so musl's `getrlimit` sees
//!   defined data instead of uninitialised memory).
//! * `fcntl(F_GETFL)` reports `O_RDWR` for every descriptor - the
//!   `File`/`Console` traits do not expose open flags.
//! * `gettid` == `getpid` (the compat layer is single-threaded for now).

use core::sync::atomic::{AtomicU64, Ordering};

use rkos_linux_abi::traits::{File, FileStat};
use rkos_linux_abi::{Console, Errno, SyscallArgs, SyscallResult, UserMemory, UserPtr};

use crate::dispatch::SyscallCtx;
use crate::mem::{current_brk, HEAP_BASE, HEAP_MAX};

/// Scratch buffer size for `read`/`write`/`getrandom` (stack, bytes).
const CHUNK: usize = 512;
/// Largest ioctl argument buffer (the fb `var_screeninfo` is 160 bytes).
const MAX_IOCTL_BUF: usize = 160;
/// Linux caps `read`/`write` counts at `0x7ffff000`; do the same.
const MAX_RW_COUNT: u64 = 0x7FFF_F000;
/// Maximum path length accepted by `openat`.
const PATH_MAX: usize = 4096;
/// `getrandom` never returns more than 32 MiB in one call.
const MAX_RANDOM: u64 = 32 * 1024 * 1024;

/// Size of one `struct utsname` field (including the NUL).
const UTS_FIELD: usize = 65;
/// `sizeof(struct new_utsname)` on arm64 (6 x 65).
const UTS_LEN: usize = UTS_FIELD * 6;
/// `sizeof(struct sysinfo)` on 64-bit Linux.
const SYSINFO_LEN: usize = 112;
/// `sizeof(struct termios)` (asm-generic: 4 x u32 + c_line + 19 c_cc).
const TERMIOS_LEN: usize = 36;
/// `sizeof(struct sigaction)` in the arm64 kernel ABI.
const ACT_LEN: usize = 32;
/// `sizeof(kernel_sigset_t)` on arm64.
const SIGSET_LEN: usize = 8;

/// `AT_FDCWD` for `openat`.
pub const AT_FDCWD: i32 = -100;
/// `O_CLOEXEC` (only flag accepted by `dup3`).
pub const O_CLOEXEC: u64 = 0o2000000;
/// `O_RDWR`, reported by `fcntl(F_GETFL)`.
pub const O_RDWR: u32 = 0o2;
/// `O_NONBLOCK` (accepted by `pipe2`, hints on sockets).
pub const O_NONBLOCK: u64 = 0o4000;

// `fcntl` commands.
/// `F_DUPFD`.
pub const F_DUPFD: u32 = 0;
/// `F_GETFD`.
pub const F_GETFD: u32 = 1;
/// `F_SETFD`.
pub const F_SETFD: u32 = 2;
/// `F_GETFL`.
pub const F_GETFL: u32 = 3;
/// `F_SETFL`.
pub const F_SETFL: u32 = 4;
/// `F_DUPFD_CLOEXEC`.
pub const F_DUPFD_CLOEXEC: u32 = 1030;

// `ioctl` requests.
/// `TCGETS`.
pub const TCGETS: u32 = 0x5401;
/// `TCSETS`.
pub const TCSETS: u32 = 0x5402;
/// `TCSETSW`.
pub const TCSETSW: u32 = 0x5403;
/// `TCSETSF`.
pub const TCSETSF: u32 = 0x5404;

// `clock_gettime`/`clock_getres` ids.
/// `CLOCK_REALTIME`.
pub const CLOCK_REALTIME: i32 = 0;
/// `CLOCK_MONOTONIC`.
pub const CLOCK_MONOTONIC: i32 = 1;
/// `CLOCK_PROCESS_CPUTIME_ID`.
pub const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
/// `CLOCK_THREAD_CPUTIME_ID`.
pub const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
/// `CLOCK_MONOTONIC_RAW`.
pub const CLOCK_MONOTONIC_RAW: i32 = 4;
/// `CLOCK_REALTIME_COARSE`.
pub const CLOCK_REALTIME_COARSE: i32 = 5;
/// `CLOCK_MONOTONIC_COARSE`.
pub const CLOCK_MONOTONIC_COARSE: i32 = 6;
/// `CLOCK_BOOTTIME`.
pub const CLOCK_BOOTTIME: i32 = 7;
/// `CLOCK_REALTIME_ALARM`.
pub const CLOCK_REALTIME_ALARM: i32 = 8;
/// `CLOCK_BOOTTIME_ALARM`.
pub const CLOCK_BOOTTIME_ALARM: i32 = 9;
/// `TIMER_ABSTIME` for `clock_nanosleep`.
pub const TIMER_ABSTIME: u64 = 1;

// `futex` operations (low 7 bits of the op argument).
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_CMD_MASK: u64 = 0x7F;
/// `FUTEX_PRIVATE_FLAG`: waiters are matched within the thread group.
const FUTEX_PRIVATE_FLAG: u64 = 128;

/// Clock resolution reported by `clock_getres` (1 ms timer tick).
const CLOCK_RESOLUTION_NS: i64 = 1_000_000;

/// `sysname` reported by `uname`.
pub const UTS_SYSNAME: &str = "Linux";
/// `nodename` reported by `uname`.
pub const UTS_NODENAME: &str = "rkos";
/// `release` reported by `uname`.
pub const UTS_RELEASE: &str = "0.2.0-rkos";
/// `version` reported by `uname`.
pub const UTS_VERSION: &str = "#1 rkos 0.2.0-rkos";
/// `machine` reported by `uname`.
pub const UTS_MACHINE: &str = "aarch64";
/// `domainname` reported by `uname`.
pub const UTS_DOMAINNAME: &str = "(none)";

/// Total RAM reported by `sysinfo` (the heap window; the real frame allocator
/// is not visible from this layer).
pub const SYSINFO_TOTAL_RAM: u64 = HEAP_MAX;

/// Last `rt_sigaction` flags seen (diagnostics/tests; no delivery).
static SIGACTION_FLAGS: AtomicU64 = AtomicU64::new(0);
/// Current signal mask as maintained by `rt_sigprocmask` (no delivery).
static SIGMASK: AtomicU64 = AtomicU64::new(0);

/// PRNG state for `getrandom` (xorshift64*, seeded lazily).
static RNG_STATE: AtomicU64 = AtomicU64::new(0);
/// Extra entropy for lazily seeding [`RNG_STATE`].
static RNG_CALLS: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// small byte/struct helpers (panic-free by construction)
// ---------------------------------------------------------------------------

pub(crate) fn le_u64(buf: &[u8], off: usize) -> u64 {
    let mut bytes = [0u8; 8];
    let mut i = 0;
    while i < 8 {
        bytes[i] = buf.get(off + i).copied().unwrap_or(0);
        i += 1;
    }
    u64::from_le_bytes(bytes)
}

pub(crate) fn le_u32(buf: &[u8], off: usize) -> u32 {
    let mut bytes = [0u8; 4];
    let mut i = 0;
    while i < 4 {
        bytes[i] = buf.get(off + i).copied().unwrap_or(0);
        i += 1;
    }
    u32::from_le_bytes(bytes)
}

fn wr_u16(buf: &mut [u8], off: usize, value: u16) {
    let bytes = value.to_le_bytes();
    let mut i = 0;
    while i < 2 {
        if let Some(slot) = buf.get_mut(off + i) {
            *slot = bytes[i];
        }
        i += 1;
    }
}

fn wr_u32(buf: &mut [u8], off: usize, value: u32) {
    let bytes = value.to_le_bytes();
    let mut i = 0;
    while i < 4 {
        if let Some(slot) = buf.get_mut(off + i) {
            *slot = bytes[i];
        }
        i += 1;
    }
}

pub(crate) fn wr_u64(buf: &mut [u8], off: usize, value: u64) {
    let bytes = value.to_le_bytes();
    let mut i = 0;
    while i < 8 {
        if let Some(slot) = buf.get_mut(off + i) {
            *slot = bytes[i];
        }
        i += 1;
    }
}

fn wr_i64(buf: &mut [u8], off: usize, value: i64) {
    wr_u64(buf, off, value as u64);
}

fn write_struct(mem: &dyn UserMemory, ptr: UserPtr, data: &[u8]) -> SyscallResult {
    mem.copy_to_user(ptr, data).map(|_| 0)
}

/// Read a `struct timespec { i64 tv_sec; i64 tv_nsec; }`.
pub(crate) fn read_timespec(mem: &dyn UserMemory, ptr: UserPtr) -> Result<(i64, i64), Errno> {
    let mut buf = [0u8; 16];
    mem.copy_from_user(ptr, &mut buf)?;
    Ok((le_u64(&buf, 0) as i64, le_u64(&buf, 8) as i64))
}

/// Validate a `timespec` and turn it into (rounded up) milliseconds.
pub(crate) fn timespec_to_ms(sec: i64, nsec: i64) -> Result<u64, Errno> {
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(Errno::Inval);
    }
    Ok((sec as u64)
        .saturating_mul(1000)
        .saturating_add((nsec as u64).div_ceil(1_000_000)))
}

/// Split milliseconds into a `timespec`, saturating at `i64::MAX` seconds.
fn ms_to_timespec(ms: u64) -> (i64, i64) {
    let sec = (ms / 1000).min(i64::MAX as u64) as i64;
    let nsec = ((ms % 1000) * 1_000_000) as i64;
    (sec, nsec)
}

// ---------------------------------------------------------------------------
// read / write
// ---------------------------------------------------------------------------

/// Destination of a `read` call.
enum ReadSink<'a> {
    Console(&'a mut dyn Console),
    File(&'a mut dyn File),
}

impl ReadSink<'_> {
    fn get(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        match self {
            ReadSink::Console(console) => console.read(buf),
            ReadSink::File(file) => file.read(buf),
        }
    }
}

/// Destination of a `write` call.
enum WriteSink<'a> {
    Console(&'a mut dyn Console),
    File(&'a mut dyn File),
}

impl WriteSink<'_> {
    fn put(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        match self {
            WriteSink::Console(console) => console.write(buf),
            WriteSink::File(file) => file.write(buf),
        }
    }
}

/// Copy `count` bytes from user memory into `sink`.
fn copy_to_sink(
    mem: &dyn UserMemory,
    sink: &mut WriteSink<'_>,
    ptr: UserPtr,
    count: u64,
) -> SyscallResult {
    let mut buf = [0u8; CHUNK];
    let mut done: u64 = 0;
    let mut left = count;
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        let src = match ptr.checked_add(done) {
            Some(src) => src,
            None => {
                return if done == 0 {
                    Err(Errno::Fault)
                } else {
                    Ok(done)
                }
            }
        };
        if let Err(err) = mem.copy_from_user(src, &mut buf[..n]) {
            return if done == 0 { Err(err) } else { Ok(done) };
        }
        match sink.put(&buf[..n]) {
            Ok(0) => return Ok(done),
            Ok(written) => {
                let written = written.min(n);
                done += written as u64;
                if written < n {
                    return Ok(done);
                }
                left -= n as u64;
            }
            Err(err) => return if done == 0 { Err(err) } else { Ok(done) },
        }
    }
    Ok(done)
}

/// Copy `count` bytes from `sink` into user memory.
fn copy_from_sink(
    mem: &dyn UserMemory,
    sink: &mut ReadSink<'_>,
    ptr: UserPtr,
    count: u64,
) -> SyscallResult {
    let mut buf = [0u8; CHUNK];
    let mut done: u64 = 0;
    let mut left = count;
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        let dst = match ptr.checked_add(done) {
            Some(dst) => dst,
            None => {
                return if done == 0 {
                    Err(Errno::Fault)
                } else {
                    Ok(done)
                }
            }
        };
        // Validate before consuming input, so a fully bad buffer does not eat
        // bytes from the console/file.
        if let Err(err) = mem.validate_write(dst, n as u64) {
            return if done == 0 { Err(err) } else { Ok(done) };
        }
        match sink.get(&mut buf[..n]) {
            Ok(0) => return Ok(done),
            Ok(read) => {
                let read = read.min(n);
                if let Err(err) = mem.copy_to_user(dst, &buf[..read]) {
                    return if done == 0 { Err(err) } else { Ok(done) };
                }
                done += read as u64;
                // A short read is not necessarily EOF: keep filling the
                // caller's buffer (PkgFs/module backends may return partial
                // chunks). `read == 0` is the only EOF signal.
                left -= read as u64;
            }
            Err(err) => return if done == 0 { Err(err) } else { Ok(done) },
        }
    }
    Ok(done)
}

/// `read(fd, buf, count)`.
///
/// `fd` 0/1/2 go to the console, everything else through
/// [`rkos_linux_abi::FileTable`]. A bad user buffer is [`Errno::Fault`]; a
/// partially written buffer returns the byte count written so far.
pub fn read(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    if args.a2 == 0 {
        return Ok(0);
    }
    let ptr = UserPtr(args.a1);
    let count = args.a2.min(MAX_RW_COUNT);
    if fd <= 2 {
        let mut sink = ReadSink::Console(&mut *ctx.console);
        copy_from_sink(&*ctx.mem, &mut sink, ptr, count)
    } else {
        let file = ctx.files.fd(fd)?;
        let mut sink = ReadSink::File(file);
        copy_from_sink(&*ctx.mem, &mut sink, ptr, count)
    }
}

/// `write(fd, buf, count)`.
///
/// `fd` 0/1/2 go to the console, everything else through
/// [`rkos_linux_abi::FileTable`]. `count == 0` succeeds without touching user
/// memory.
pub fn write(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    if args.a2 == 0 {
        return Ok(0);
    }
    let ptr = UserPtr(args.a1);
    let count = args.a2.min(MAX_RW_COUNT);
    if fd <= 2 {
        let mut sink = WriteSink::Console(&mut *ctx.console);
        copy_to_sink(&*ctx.mem, &mut sink, ptr, count)
    } else {
        let file = ctx.files.fd(fd)?;
        let mut sink = WriteSink::File(file);
        copy_to_sink(&*ctx.mem, &mut sink, ptr, count)
    }
}

// ---------------------------------------------------------------------------
// readv / writev
// ---------------------------------------------------------------------------

const IOV_MAX: u64 = 1024;
const IOV_BYTES_MAX: u64 = 1024 * 1024;

fn iovec(ctx: &mut SyscallCtx<'_>, fd: i32, ptr: u64, count: u64, is_write: bool) -> Result<u64, Errno> {
    if count == 0 {
        return Ok(0);
    }
    if count > IOV_MAX {
        return Err(Errno::Inval);
    }
    let table_len = count.checked_mul(16).ok_or(Errno::Inval)?;
    if table_len > IOV_BYTES_MAX {
        return Err(Errno::Inval);
    }
    let mut total = 0u64;
    for index in 0..count {
        let mut raw = [0u8; 16];
        let entry = ptr.checked_add(index * 16).ok_or(Errno::Inval)?;
        ctx.mem.copy_from_user(UserPtr(entry), &mut raw)?;
        let base = u64::from_le_bytes(raw[0..8].try_into().unwrap());
        let len = u64::from_le_bytes(raw[8..16].try_into().unwrap());
        if len == 0 {
            continue;
        }
        total = total.checked_add(len).ok_or(Errno::Inval)?;
        if total > IOV_BYTES_MAX {
            return Err(Errno::Inval);
        }
        let args = SyscallArgs::new(fd as u64, base, len, 0, 0, 0);
        // Reuse the canonical single-buffer path (console/file dispatch).
        let result = if is_write { write(ctx, &args) } else { read(ctx, &args) };
        match result {
            Ok(done) => {
                if done < len {
                    return Ok(total.saturating_sub(len).saturating_add(done));
                }
            }
            Err(error) => {
                if total > len {
                    return Ok(total - len);
                }
                return Err(error);
            }
        }
    }
    Ok(total)
}

pub fn writev(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 { return Err(Errno::BadF); }
    iovec(ctx, fd, args.a1, args.a2, true)
}

pub fn readv(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 { return Err(Errno::BadF); }
    iovec(ctx, fd, args.a1, args.a2, false)
}

// ---------------------------------------------------------------------------
// process / identity
// ---------------------------------------------------------------------------

/// `exit(status)` - never returns; delegates to
/// [`rkos_linux_abi::ProcessApi::exit`].
pub fn exit(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    ctx.proc.exit(args.a0 as i32)
}

/// `exit_group(status)` - never returns; delegates to
/// [`rkos_linux_abi::ProcessApi::exit_group`].
pub fn exit_group(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    ctx.proc.exit_group(args.a0 as i32)
}

/// `getpid()`.
pub fn getpid(ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(ctx.proc.tgid() as u64)
}

/// `getppid()`.
pub fn getppid(ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(ctx.proc.ppid() as u64)
}

/// `gettid()` - same as `getpid` (single-threaded compat layer).
pub fn gettid(ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(ctx.proc.pid() as u64)
}

/// `getuid()` - always 0 (root).
pub fn getuid(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `geteuid()` - always 0 (root).
pub fn geteuid(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `getgid()` - always 0 (root).
pub fn getgid(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `getegid()` - always 0 (root).
pub fn getegid(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `set_tid_address(tidptr)` - returns the calling tid (== pid).
///
/// The pointer is not stored; nothing in the compat layer uses it yet.
pub fn set_tid_address(ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(ctx.proc.pid() as u64)
}

/// `set_robust_list(head, len)` - accepted, no thread bookkeeping.
pub fn set_robust_list(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}

/// `sched_yield()`.
pub fn sched_yield(ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    ctx.proc.yield_now();
    Ok(0)
}

/// `prlimit64(pid, resource, new_limit, old_limit)`.
///
/// No limits are tracked: `new_limit` is ignored and `old_limit` (if non-null)
/// is filled with `RLIM_INFINITY` / `RLIM_INFINITY`.
pub fn prlimit64(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let old_limit = UserPtr(args.a3);
    if !old_limit.is_null() {
        let mut buf = [0u8; 16];
        wr_u64(&mut buf, 0, u64::MAX); // RLIM_INFINITY
        wr_u64(&mut buf, 8, u64::MAX);
        ctx.mem.copy_to_user(old_limit, &buf)?;
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// time
// ---------------------------------------------------------------------------

fn check_clock(clock_id: i32) -> Result<(), Errno> {
    if (CLOCK_REALTIME..=CLOCK_BOOTTIME_ALARM).contains(&clock_id) {
        Ok(())
    } else {
        Err(Errno::Inval)
    }
}

/// Milliseconds for a clock id (monotonic or wall clock).
fn clock_ms(ctx: &SyscallCtx<'_>, clock_id: i32) -> Result<u64, Errno> {
    check_clock(clock_id)?;
    match clock_id {
        CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID => Ok(0),
        // Wall-clock ids: use the RTC when the runner provided one.
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE | CLOCK_REALTIME_ALARM => Ok(ctx
            .clock
            .map(|clock| clock.realtime_ms())
            .unwrap_or(ctx.epoch_ms)),
        // Everything else is relative to boot.
        _ => Ok(ctx
            .clock
            .map(|clock| clock.monotonic_ms())
            .unwrap_or(ctx.epoch_ms)),
    }
}

/// `(tv_sec, tv_nsec)` for a clock id.
fn clock_value(ctx: &SyscallCtx<'_>, clock_id: i32) -> Result<(i64, i64), Errno> {
    Ok(ms_to_timespec(clock_ms(ctx, clock_id)?))
}

/// `clock_gettime(clockid, tp)`.
///
/// `CLOCK_MONOTONIC`/`CLOCK_REALTIME` (and the other wall-clock ids) are
/// derived from `ctx.epoch_ms`; CPU-time clocks report 0.
pub fn clock_gettime(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let clock_id = args.a0 as i32;
    let tp = UserPtr(args.a1);
    if tp.is_null() {
        return Err(Errno::Fault);
    }
    let (sec, nsec) = clock_value(ctx, clock_id)?;
    let mut buf = [0u8; 16];
    wr_i64(&mut buf, 0, sec);
    wr_i64(&mut buf, 8, nsec);
    write_struct(&*ctx.mem, tp, &buf)
}

/// `clock_getres(clockid, res)` - reports a 1 ms resolution.
pub fn clock_getres(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let clock_id = args.a0 as i32;
    check_clock(clock_id)?;
    let res = UserPtr(args.a1);
    if res.is_null() {
        return Ok(0);
    }
    let mut buf = [0u8; 16];
    wr_i64(&mut buf, 0, 0);
    wr_i64(&mut buf, 8, CLOCK_RESOLUTION_NS);
    write_struct(&*ctx.mem, res, &buf)
}

/// `nanosleep(req, rem)` - sleeps through
/// [`rkos_linux_abi::ProcessApi::sleep_ms`].
///
/// `rem` is never written: this layer does not interrupt sleeps.
pub fn nanosleep(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let (sec, nsec) = read_timespec(&*ctx.mem, UserPtr(args.a0))?;
    let ms = timespec_to_ms(sec, nsec)?;
    if ms > 0 {
        ctx.proc.sleep_ms(ms);
    }
    Ok(0)
}

/// `clock_nanosleep(clockid, flags, req, rem)`.
///
/// Supports relative sleeps and `TIMER_ABSTIME` against the selected clock
/// (RTC for `CLOCK_REALTIME`, boot time otherwise); returns immediately when
/// the absolute deadline has already passed.
pub fn clock_nanosleep(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let clock_id = args.a0 as i32;
    let flags = args.a1;
    check_clock(clock_id)?;
    if flags & !TIMER_ABSTIME != 0 {
        return Err(Errno::Inval);
    }
    let (sec, nsec) = read_timespec(&*ctx.mem, UserPtr(args.a2))?;
    let target_ms = timespec_to_ms(sec, nsec)?;
    let sleep_ms = if flags & TIMER_ABSTIME != 0 {
        target_ms.saturating_sub(clock_ms(ctx, clock_id)?)
    } else {
        target_ms
    };
    if sleep_ms > 0 {
        ctx.proc.sleep_ms(sleep_ms);
    }
    Ok(0)
}

/// `gettimeofday(tv, tz)`.
///
/// `tv` is filled from the wall clock (RTC if available, else `epoch_ms`);
/// `tz` (legacy) is zeroed when non-null.
pub fn gettimeofday(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let now = ctx
        .clock
        .map(|clock| clock.realtime_ms())
        .unwrap_or(ctx.epoch_ms);
    let (sec, nsec) = ms_to_timespec(now);
    let tv = UserPtr(args.a0);
    if !tv.is_null() {
        let mut buf = [0u8; 16];
        wr_i64(&mut buf, 0, sec);
        wr_i64(&mut buf, 8, nsec / 1000);
        ctx.mem.copy_to_user(tv, &buf)?;
    }
    let tz = UserPtr(args.a1);
    if !tz.is_null() {
        let zero = [0u8; 8];
        ctx.mem.copy_to_user(tz, &zero)?;
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// uname / sysinfo
// ---------------------------------------------------------------------------

fn put_uts_field(buf: &mut [u8; UTS_LEN], index: usize, value: &str) {
    let start = index * UTS_FIELD;
    let bytes = value.as_bytes();
    let len = bytes.len().min(UTS_FIELD - 1);
    let mut i = 0;
    while i < len {
        buf[start + i] = bytes[i];
        i += 1;
    }
}

/// `uname(buf)` - fills `struct new_utsname` (6 fields of 65 bytes):
///
/// | field | value |
/// |---|---|
/// | `sysname` | `Linux` |
/// | `nodename` | `rkos` |
/// | `release` | `0.2.0-rkos` |
/// | `version` | `#1 rkos 0.2.0-rkos` |
/// | `machine` | `aarch64` |
/// | `domainname` | `(none)` |
pub fn uname(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let mut buf = [0u8; UTS_LEN];
    put_uts_field(&mut buf, 0, UTS_SYSNAME);
    put_uts_field(&mut buf, 1, UTS_NODENAME);
    put_uts_field(&mut buf, 2, UTS_RELEASE);
    put_uts_field(&mut buf, 3, UTS_VERSION);
    put_uts_field(&mut buf, 4, UTS_MACHINE);
    put_uts_field(&mut buf, 5, UTS_DOMAINNAME);
    write_struct(&*ctx.mem, UserPtr(args.a0), &buf)
}

/// `sysinfo(info)`.
///
/// Fills `struct sysinfo` (112 bytes on 64-bit): `uptime` in seconds,
/// `totalram`/`freeram` in bytes (`mem_unit = 1`), `procs = 1`, no swap, no
/// load averages. `freeram` is `SYSINFO_TOTAL_RAM` minus the used `brk` heap.
pub fn sysinfo(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let mut buf = [0u8; SYSINFO_LEN];
    let used = current_brk(ctx)
        .saturating_sub(HEAP_BASE)
        .min(SYSINFO_TOTAL_RAM);
    wr_u64(&mut buf, 0, ctx.epoch_ms / 1000); // uptime [s]
                                              // loads[3] = 0 (offsets 8, 16, 24)
    wr_u64(&mut buf, 32, SYSINFO_TOTAL_RAM); // totalram
    wr_u64(&mut buf, 40, SYSINFO_TOTAL_RAM - used); // freeram
                                                    // sharedram, bufferram, totalswap, freeswap = 0 (48..80)
    wr_u16(&mut buf, 80, 1); // procs
    wr_u16(&mut buf, 82, 0); // pad
                             // totalhigh/freehigh = 0 (88, 96)
    wr_u32(&mut buf, 104, 1); // mem_unit
    write_struct(&*ctx.mem, UserPtr(args.a0), &buf)
}

// ---------------------------------------------------------------------------
// getrandom
// ---------------------------------------------------------------------------

/// One xorshift64* step; `ctx` supplies entropy for the initial seed.
fn next_random(ctx: &SyscallCtx<'_>) -> u64 {
    let mut old = RNG_STATE.load(Ordering::Relaxed);
    loop {
        let mut state = if old == 0 {
            let calls = RNG_CALLS.fetch_add(1, Ordering::Relaxed);
            let seed = ctx.epoch_ms
                ^ ((ctx.proc.pid() as u64) << 32)
                ^ (ctx as *const SyscallCtx<'_> as usize as u64)
                ^ calls.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            }
        } else {
            old
        };
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let next = if state == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            state
        };
        match RNG_STATE.compare_exchange_weak(old, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next.wrapping_mul(0x2545_F491_4F6C_DD1D),
            Err(actual) => old = actual,
        }
    }
}

fn fill_random(ctx: &SyscallCtx<'_>, buf: &mut [u8]) {
    let mut offset = 0;
    while offset < buf.len() {
        let value = next_random(ctx).to_le_bytes();
        let mut i = 0;
        while i < 8 && offset + i < buf.len() {
            buf[offset + i] = value[i];
            i += 1;
        }
        offset += 8;
    }
}

/// `getrandom(buf, buflen, flags)`.
///
/// Backed by a small xorshift64* PRNG seeded from the timer, pid and a stack
/// address; good enough for libc/`AT_RANDOM`/hash seeds, not a CSPRNG.
/// `flags` may be 0, `GRND_NONBLOCK` (1), `GRND_RANDOM` (2) or
/// `GRND_INSECURE` (4); the call never blocks.
pub fn getrandom(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let ptr = UserPtr(args.a0);
    let len = args.a1.min(MAX_RANDOM);
    let flags = args.a2;
    if flags & !(0b111) != 0 {
        return Err(Errno::Inval);
    }
    if len == 0 {
        return Ok(0);
    }
    let mut buf = [0u8; CHUNK];
    let mut done: u64 = 0;
    while done < len {
        let n = (len - done).min(buf.len() as u64) as usize;
        fill_random(ctx, &mut buf[..n]);
        let dst = match ptr.checked_add(done) {
            Some(dst) => dst,
            None => {
                return if done == 0 {
                    Err(Errno::Fault)
                } else {
                    Ok(done)
                }
            }
        };
        if let Err(err) = ctx.mem.copy_to_user(dst, &buf[..n]) {
            return if done == 0 { Err(err) } else { Ok(done) };
        }
        done += n as u64;
    }
    Ok(done)
}

// ---------------------------------------------------------------------------
// futex
// ---------------------------------------------------------------------------

/// `futex(uaddr, op, val, timeout, uaddr2, val3)`.
///
/// `FUTEX_WAIT` compares the 32-bit word (mismatch → `EAGAIN`) and parks the
/// thread through [`rkos_linux_abi::ProcessApi::futex_wait`] (timeout →
/// `ETIMEDOUT`, `FUTEX_PRIVATE_FLAG` honoured). `FUTEX_WAKE` wakes up to `val`
/// waiters and returns their count. Waiting itself belongs to the kernel
/// scheduler; this layer only validates and marshals.
pub fn futex(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let uaddr = args.a0;
    let op = args.a1;
    let val = args.a2 as u32;
    if uaddr == 0 || uaddr & 3 != 0 {
        return Err(Errno::Inval);
    }
    let private = op & FUTEX_PRIVATE_FLAG != 0;
    match op & FUTEX_CMD_MASK {
        FUTEX_WAIT => {
            let mut buf = [0u8; 4];
            ctx.mem.copy_from_user(UserPtr(uaddr), &mut buf)?;
            let current = le_u32(&buf, 0);
            if current != val {
                return Err(Errno::Again);
            }
            let timeout_ms = read_futex_timeout(&*ctx.mem, args.a3)?;
            ctx.proc.futex_wait(uaddr, val, private, timeout_ms)?;
            Ok(0)
        }
        FUTEX_WAKE => Ok(ctx.proc.futex_wake(uaddr, val as usize, private)? as u64),
        _ => Err(Errno::NotSupp),
    }
}

/// Read a relative `struct timespec` (seconds, nanoseconds) as milliseconds.
fn read_futex_timeout(
    mem: &dyn rkos_linux_abi::UserMemory,
    pointer: u64,
) -> Result<Option<u64>, Errno> {
    if pointer == 0 {
        return Ok(None);
    }
    let mut buffer = [0u8; 16];
    mem.copy_from_user(UserPtr(pointer), &mut buffer)?;
    let seconds = u64::from_le_bytes(buffer[0..8].try_into().unwrap_or_default());
    let nanos = u64::from_le_bytes(buffer[8..16].try_into().unwrap_or_default());
    Ok(Some(
        seconds
            .saturating_mul(1000)
            .saturating_add(nanos / 1_000_000),
    ))
}

// ---------------------------------------------------------------------------
// ioctl / fcntl / dup
// ---------------------------------------------------------------------------

/// A plausible `struct termios` for a serial console.
///
/// `ICRNL|IXON`, `OPOST|ONLCR`, `B38400|CS8|CREAD`,
/// `ISIG|ICANON|ECHO|ECHOE|ECHOK|IEXTEN`, `VEOF = ^D`, `VERASE = ^?`,
/// `VMIN = 1`, `VTIME = 0`.
fn default_termios() -> [u8; TERMIOS_LEN] {
    let mut termios = [0u8; TERMIOS_LEN];
    wr_u32(&mut termios, 0, 0x0400 | 0x0100); // IXON | ICRNL
    wr_u32(&mut termios, 4, 0x0001 | 0x0004); // OPOST | ONLCR
    wr_u32(&mut termios, 8, 0x000F | 0x0030 | 0x0080); // B38400|CS8|CREAD
    wr_u32(
        &mut termios,
        12,
        0x0001 | 0x0002 | 0x0008 | 0x0010 | 0x0020 | 0x8000,
    );
    termios[16] = 0; // c_line
    termios[17] = 0x03; // VINTR = ^C
    termios[17 + 2] = 0x7F; // VERASE = DEL
    termios[17 + 4] = 0x04; // VEOF = ^D
    termios[17 + 5] = 0; // VTIME
    termios[17 + 6] = 1; // VMIN
    termios
}

/// Does `fd` exist? 0/1/2 are the console and always exist; higher numbers are
/// checked against the file table.
fn require_fd(ctx: &mut SyscallCtx<'_>, fd: i32) -> Result<(), Errno> {
    if fd < 0 {
        return Err(Errno::BadF);
    }
    if fd <= 2 {
        return Ok(());
    }
    ctx.files.fd(fd).map(|_| ())
}

/// Fake console `struct winsize`: 24 rows x 80 columns.
fn default_winsize() -> [u8; 8] {
    let mut winsize = [0u8; 8];
    winsize[0..2].copy_from_slice(&24u16.to_le_bytes());
    winsize[2..4].copy_from_slice(&80u16.to_le_bytes());
    winsize
}

/// `getdents64(fd, dirp, count)` for directory descriptors.
///
/// The file table owns the directory cursor and writes `linux_dirent64`
/// records; this layer only copies them to user memory. Large `count`s are
/// served in bounded chunks (a short read is valid for `getdents64`).
pub fn getdents64(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    let ptr = UserPtr(args.a1);
    let count = args.a2;
    if ptr.is_null() {
        return Err(Errno::Fault);
    }
    if count == 0 {
        return Err(Errno::Inval);
    }
    const MAX_CHUNK: usize = 4096;
    let size = core::cmp::min(count, MAX_CHUNK as u64) as usize;
    let mut buffer = [0u8; MAX_CHUNK];
    let written = ctx.files.readdir(fd, &mut buffer[..size])?;
    if written > size {
        return Err(Errno::Io);
    }
    ctx.mem.copy_to_user(ptr, &buffer[..written])?;
    Ok(written as u64)
}

/// `sizeof(struct stat)` in the arm64 Linux ABI (asm-generic layout).
const STAT_LEN: usize = 128;
/// `st_blksize` reported for every descriptor.
const STAT_BLKSIZE: i32 = 4096;

/// Encode [`FileStat`] as an arm64 Linux `struct stat`.
///
/// Layout (`asm-generic/stat.h`): `st_dev` 0, `st_ino` 8, `st_mode` 16,
/// `st_nlink` 20, `st_uid` 24, `st_gid` 28, `st_rdev` 32, padding 40,
/// `st_size` 48, `st_blksize` 56, `st_blocks` 64, timestamps from 72.
/// Userland apps read `st_mode` at offset 16 and `st_size` at 48.
fn encode_stat(stat: &FileStat, out: &mut [u8; STAT_LEN]) {
    out.fill(0);
    out[8..16].copy_from_slice(&stat.ino.to_le_bytes());
    out[16..20].copy_from_slice(&stat.mode.to_le_bytes());
    out[20..24].copy_from_slice(&stat.nlink.to_le_bytes());
    out[48..56].copy_from_slice(&stat.size.to_le_bytes());
    out[56..60].copy_from_slice(&STAT_BLKSIZE.to_le_bytes());
    let blocks = stat.size.div_ceil(512);
    out[64..72].copy_from_slice(&(blocks as i64).to_le_bytes());
}

/// Write `stat` as a `struct stat` to user memory.
///
/// Shared by the syscall layer (`fstat`) and the kernel's `newfstatat`
/// handler, which has to resolve the path against the process cwd first.
pub fn write_stat(mem: &mut dyn UserMemory, pointer: u64, stat: &FileStat) -> SyscallResult {
    let mut buffer = [0u8; STAT_LEN];
    encode_stat(stat, &mut buffer);
    mem.copy_to_user(UserPtr(pointer), &buffer)?;
    Ok(0)
}

/// `fstat(fd, statbuf)` - metadata of an open descriptor.
pub fn fstat(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    let stat = ctx.files.fd(fd)?.stat();
    write_stat(ctx.mem, args.a1, &stat)
}

/// `ioctl(fd, request, arg)`.
///
/// The user buffer is copied into a stack buffer (request specific size, see
/// [`rkos_linux_abi::ioctl`]), the kernel address of that buffer is handed to
/// [`rkos_linux_abi::FileTable::ioctl`] and the result is copied back.
/// Supported requests: `TCGETS`/`TCSETS*`, `TIOCGWINSZ`/`TIOCSWINSZ` and the
/// rkos framebuffer requests [`rkos_linux_abi::ioctl::FBIOGETINFO`],
/// [`rkos_linux_abi::ioctl::FBIOGETMODE`], [`rkos_linux_abi::ioctl::FBIOSETMODE`],
/// [`rkos_linux_abi::ioctl::FBIOFLUSH`]. Unknown requests report
/// [`Errno::NotTy`].
///
/// The console descriptors fall back to a fake termios/winsize when the file
/// table has no TTY implementation for them (pure host tests); a real VFS
/// implementation always wins.
pub fn ioctl(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    use rkos_linux_abi::ioctl as abi;

    let fd = args.a0 as i32;
    let request = args.a1;
    let arg = UserPtr(args.a2);
    require_fd(ctx, fd)?;

    let Some(size) = abi::buffer_len(request) else {
        return Err(Errno::NotTy);
    };
    if size > MAX_IOCTL_BUF {
        return Err(Errno::Inval);
    }
    let mut buffer = [0u8; MAX_IOCTL_BUF];
    if abi::needs_input(request) {
        if arg.is_null() {
            return Err(Errno::Fault);
        }
        ctx.mem.copy_from_user(arg, &mut buffer[..size])?;
    }

    let kernel_arg = if size == 0 { 0 } else { buffer.as_ptr() as u64 };
    match ctx.files.ioctl(fd, request, kernel_arg) {
        Ok(value) => {
            if abi::needs_output(request) {
                if arg.is_null() {
                    return Err(Errno::Fault);
                }
                ctx.mem.copy_to_user(arg, &buffer[..size])?;
            }
            Ok(value)
        }
        Err(Errno::NotTy) | Err(Errno::BadF) if fd <= 2 && !abi::is_framebuffer(request) => {
            // Host/host-test fallback: a plausible console.
            if arg.is_null() {
                return Err(Errno::Fault);
            }
            match request {
                x if x == abi::TCGETS => {
                    let termios = default_termios();
                    ctx.mem.copy_to_user(arg, &termios)?;
                    Ok(0)
                }
                x if x == abi::TCSETS || x == abi::TCSETSW || x == abi::TCSETSF => Ok(0),
                x if x == abi::TIOCGWINSZ => {
                    ctx.mem.copy_to_user(arg, &default_winsize())?;
                    Ok(0)
                }
                x if x == abi::TIOCSWINSZ => Ok(0),
                _ => Err(Errno::NotTy),
            }
        }
        Err(err) => Err(err),
    }
}

/// `fcntl(fd, cmd, arg)`.
///
/// Implements `F_DUPFD`, `F_DUPFD_CLOEXEC`, `F_GETFD`, `F_SETFD`, `F_GETFL`,
/// `F_SETFL`; `F_GETFL` always reports `O_RDWR`. Unknown commands return
/// [`Errno::Inval`].
pub fn fcntl(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    let cmd = args.a1 as u32;
    require_fd(ctx, fd)?;
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let new_fd = ctx.files.dup(fd)?;
            Ok(new_fd as u64)
        }
        F_GETFD | F_SETFD | F_SETFL => Ok(0),
        F_GETFL => Ok(O_RDWR as u64),
        _ => Err(Errno::Inval),
    }
}

/// `dup(oldfd)`.
///
/// Delegates to [`rkos_linux_abi::FileTable::dup`]; the console descriptors
/// (0/1/2) must be mirrored by the file table implementation for this to work.
pub fn dup(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    let new_fd = ctx.files.dup(fd)?;
    Ok(new_fd as u64)
}

/// `dup3(oldfd, newfd, flags)`.
///
/// Only `O_CLOEXEC` is accepted as a flag; `oldfd == newfd` is
/// [`Errno::Inval`] (Linux semantics).
pub fn dup3(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let old_fd = args.a0 as i32;
    let new_fd = args.a1 as i32;
    let flags = args.a2;
    if flags & !O_CLOEXEC != 0 {
        return Err(Errno::Inval);
    }
    if old_fd < 0 || new_fd < 0 {
        return Err(Errno::BadF);
    }
    if old_fd == new_fd {
        return Err(Errno::Inval);
    }
    ctx.files.dup2(old_fd, new_fd)?;
    Ok(new_fd as u64)
}

/// `pipe2(fds, flags)`.
///
/// Creates the pipe through [`rkos_linux_abi::FileTable::pipe`] and stores
/// `{read_fd, write_fd}` as two little-endian `i32` at `fds`.
pub fn pipe2(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fds_ptr = UserPtr(args.a0);
    let flags = args.a1;
    if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
        return Err(Errno::Inval);
    }
    if fds_ptr.is_null() {
        return Err(Errno::Fault);
    }
    let (read_fd, write_fd) = ctx.files.pipe()?;
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&read_fd.to_le_bytes());
    bytes[4..].copy_from_slice(&write_fd.to_le_bytes());
    ctx.mem.copy_to_user(fds_ptr, &bytes)?;
    Ok(0)
}

/// `memfd_create(name, flags)`.
///
/// Creates an anonymous, mappable shared-memory file; the name is limited to
/// 249 bytes (Linux `MFD_NAME_MAX - 1`). `flags` may contain
/// `MFD_CLOEXEC`/`MFD_ALLOW_SEALING`.
pub fn memfd_create(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    use rkos_linux_abi::socket::{MFD_ALLOW_SEALING, MFD_CLOEXEC};

    let flags = args.a1 as u32;
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING) != 0 {
        return Err(Errno::Inval);
    }
    let name_ptr = UserPtr(args.a0);
    if name_ptr.is_null() {
        return Err(Errno::Fault);
    }
    let name = ctx.mem.copy_string_from_user(name_ptr, 250)?;
    let fd = ctx.files.memfd_create(name, flags)?;
    Ok(fd as u64)
}

/// `ftruncate(fd, length)`.
pub fn ftruncate(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    ctx.files.ftruncate(fd, args.a1)?;
    Ok(0)
}

// ---------------------------------------------------------------------------
// minimal file syscalls (only delegating to FileTable)
// ---------------------------------------------------------------------------

/// `openat(dirfd, path, flags, mode)`.
///
/// `path` is copied out of user memory (NUL-terminated, max 4096 bytes) and
/// handed to [`rkos_linux_abi::FileTable::open`]; `dirfd` may only be
/// `AT_FDCWD` or a non-negative descriptor (the table has no per-directory
/// lookup yet, so it is otherwise ignored).
pub fn openat(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let dirfd = args.a0 as i32;
    if dirfd != AT_FDCWD && dirfd < 0 {
        return Err(Errno::BadF);
    }
    let flags = args.a2 as u32;
    let mode = args.a3 as u32;
    let path = ctx.mem.copy_string_from_user(UserPtr(args.a1), PATH_MAX)?;
    if path.is_empty() {
        return Err(Errno::NoEnt);
    }
    let fd = ctx.files.open(path, flags, mode)?;
    Ok(fd as u64)
}

/// `close(fd)` - delegates to [`rkos_linux_abi::FileTable::close`].
pub fn close(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    ctx.files.close(fd)?;
    Ok(0)
}

/// `fsync(fd)`/`fdatasync(fd)` - flush the descriptor's filesystem state.
///
/// rkos has no separate metadata/data split, so both syscalls share this
/// handler and delegate to [`rkos_linux_abi::FileTable::fsync`].
pub fn fsync(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    ctx.files.fsync(fd)?;
    Ok(0)
}

/// `mkdirat(dirfd, path, mode)`.
///
/// Only `AT_FDCWD` is resolvable in this layer (the table has no
/// per-directory lookup); the kernel resolves the path against the process
/// cwd before dispatching. A relative `dirfd` is therefore rejected with
/// `ENOTSUP`.
pub fn mkdirat(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let dirfd = args.a0 as i32;
    if dirfd != AT_FDCWD {
        return if dirfd < 0 {
            Err(Errno::BadF)
        } else {
            Err(Errno::NotSupp)
        };
    }
    let path = ctx.mem.copy_string_from_user(UserPtr(args.a1), PATH_MAX)?;
    if path.is_empty() {
        return Err(Errno::NoEnt);
    }
    ctx.files.mkdir(path, args.a2 as u32)?;
    Ok(0)
}

/// `lseek(fd, offset, whence)`.
///
/// TTY descriptors (`fd` 0/1/2) are not seekable ([`Errno::SPipe`]); valid
/// `whence` values are `SEEK_SET`/`SEEK_CUR`/`SEEK_END` (0..=2).
pub fn lseek(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    let offset = args.a1 as i64;
    let whence = args.a2 as u32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    if fd <= 2 {
        return Err(Errno::SPipe);
    }
    if whence > 2 {
        return Err(Errno::Inval);
    }
    let file = ctx.files.fd(fd)?;
    file.seek(offset, whence)
}

// ---------------------------------------------------------------------------
// signals (minimal)
// ---------------------------------------------------------------------------

/// Last flags seen by `rt_sigaction` (diagnostics/tests).
pub fn last_sigaction_flags() -> u64 {
    SIGACTION_FLAGS.load(Ordering::Relaxed)
}

/// Current mask maintained by `rt_sigprocmask` (diagnostics/tests).
pub fn current_sigmask() -> u64 {
    SIGMASK.load(Ordering::Relaxed)
}

/// `rt_sigaction(sig, act, oldact, sigsetsize)`.
///
/// Minimal implementation: validates `sig` (1..=64) and `sigsetsize` (8),
/// stores the handler flags from `act` in a static and zeroes `oldact`. No
/// handler is ever installed or delivered; see the module docs.
pub fn rt_sigaction(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let sig = args.a0;
    let act = UserPtr(args.a1);
    let oldact = UserPtr(args.a2);
    let sigsetsize = args.a3;
    if sig == 0 || sig > 64 {
        return Err(Errno::Inval);
    }
    if sigsetsize != SIGSET_LEN as u64 {
        return Err(Errno::Inval);
    }
    if !act.is_null() {
        let mut buf = [0u8; ACT_LEN];
        ctx.mem.copy_from_user(act, &mut buf)?;
        SIGACTION_FLAGS.store(le_u64(&buf, 8), Ordering::Relaxed);
    }
    if !oldact.is_null() {
        let zero = [0u8; ACT_LEN];
        ctx.mem.copy_to_user(oldact, &zero)?;
    }
    Ok(0)
}

/// `rt_sigprocmask(how, set, oldset, sigsetsize)`.
///
/// Applies `SIG_BLOCK` (0), `SIG_UNBLOCK` (1) or `SIG_SETMASK` (2) to a static
/// 64-bit mask (no signal is ever delivered). `sigsetsize` must be 8.
pub fn rt_sigprocmask(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let how = args.a0;
    let set = UserPtr(args.a1);
    let oldset = UserPtr(args.a2);
    let sigsetsize = args.a3;
    if sigsetsize != SIGSET_LEN as u64 {
        return Err(Errno::Inval);
    }
    if how > 2 {
        return Err(Errno::Inval);
    }
    let previous = SIGMASK.load(Ordering::Relaxed);
    if !set.is_null() {
        let mut buf = [0u8; SIGSET_LEN];
        ctx.mem.copy_from_user(set, &mut buf)?;
        let requested = le_u64(&buf, 0);
        let updated = match how {
            0 => previous | requested,
            1 => previous & !requested,
            _ => requested,
        };
        SIGMASK.store(updated, Ordering::Relaxed);
    }
    if !oldset.is_null() {
        let mut buf = [0u8; SIGSET_LEN];
        wr_u64(&mut buf, 0, previous);
        ctx.mem.copy_to_user(oldset, &buf)?;
    }
    Ok(0)
}

/// `rt_sigreturn()` - returns 0.
///
/// A real kernel restores the register frame saved by the signal trampoline.
/// This layer never delivers a signal, so the syscall is only a placeholder;
/// if the EL0 runner later implements delivery it must handle the frame there.
pub fn rt_sigreturn(_ctx: &mut SyscallCtx<'_>, _args: &SyscallArgs) -> SyscallResult {
    Ok(0)
}
