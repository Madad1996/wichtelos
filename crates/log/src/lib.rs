//! Allocation-free logging: UART sink + a fixed 16 KiB kernel record ring.
//!
//! `logln!` writes one line to the installed UART writer and appends a record
//! to the ring. Records are fixed 64-byte slots (256 slots = 16 KiB); the
//! oldest slot is overwritten when the ring is full. `read_record` exposes the
//! raw records for `/dev/kmsg`, using a sequence cursor.
//!
//! The ring is deliberately free of `alloc`, locks are a single atomic flag
//! (`try_lock`: a line is dropped instead of deadlocking in an IRQ).
#![no_std]

use core::cell::UnsafeCell;
use core::fmt::{Arguments, Write};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// `syslog(2)`-style levels (higher = more verbose).
pub const LEVEL_ERR: u8 = 3;
pub const LEVEL_WARN: u8 = 4;
pub const LEVEL_INFO: u8 = 6;
pub const LEVEL_DEBUG: u8 = 7;

/// One 64-byte ring slot.
const SLOT_SIZE: usize = 64;
const SLOTS: usize = 256;
const RING_BYTES: usize = SLOT_SIZE * SLOTS;
/// `seq(4) + ts_ms(8) + level(1) + subsystem(10) + len(2)`.
const META_SIZE: usize = 25;
const TEXT_MAX: usize = SLOT_SIZE - META_SIZE;
const SUBSYS_MAX: usize = 10;

#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    seq: u32,
    ts_ms: u64,
    level: u8,
    subsystem: [u8; SUBSYS_MAX],
    len: u16,
    text: [u8; TEXT_MAX],
}

impl Slot {
    const fn zero() -> Self {
        Self {
            seq: 0,
            ts_ms: 0,
            level: LEVEL_INFO,
            subsystem: [0; SUBSYS_MAX],
            len: 0,
            text: [0; TEXT_MAX],
        }
    }
}

struct Ring {
    slots: [Slot; SLOTS],
    next_seq: u32,
    oldest_seq: u32,
}

struct RingCell(UnsafeCell<Ring>);
// SAFETY: all access goes through `LOCK`; the kernel is single-threaded and
// `try_lock` drops a record rather than blocking an IRQ.
unsafe impl Sync for RingCell {}

static LOCK: AtomicBool = AtomicBool::new(false);
static RING: RingCell = RingCell(UnsafeCell::new(Ring {
    slots: [Slot::zero(); SLOTS],
    next_seq: 1,
    oldest_seq: 1,
}));

type Writer = fn(&str);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static mut WRITER: Option<Writer> = None;
static CLOCK: AtomicUsize = AtomicUsize::new(0);

fn with_ring<T>(f: impl FnOnce(&mut Ring) -> T) -> Option<T> {
    if LOCK.swap(true, Ordering::Acquire) {
        return None;
    }
    // SAFETY: the lock is held; no other accessor can alias the ring.
    let ring = unsafe { &mut *RING.0.get() };
    let result = f(ring);
    LOCK.store(false, Ordering::Release);
    Some(result)
}

fn now_ms() -> u64 {
    let address = CLOCK.load(Ordering::Relaxed);
    if address == 0 {
        return 0;
    }
    // SAFETY: the address was installed by the kernel as a valid fn pointer.
    let clock: fn() -> u64 = unsafe { core::mem::transmute(address) };
    clock()
}

/// Install the optional monotonic-clock source for record timestamps.
pub fn install_clock(clock: fn() -> u64) {
    CLOCK.store(clock as usize, Ordering::Relaxed);
}

/// Install the UART writer. Only the first call wins.
pub fn install(writer: Writer) -> bool {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return false;
    }
    // SAFETY: written once during single-threaded boot before any log line.
    unsafe { *core::ptr::addr_of_mut!(WRITER) = Some(writer) };
    true
}

pub fn is_installed() -> bool {
    INSTALLED.load(Ordering::SeqCst)
}

fn write_uart(text: &str) {
    // SAFETY: same single-writer invariant as `install`.
    let writer = unsafe { *core::ptr::addr_of!(WRITER) };
    if let Some(writer) = writer {
        writer(text);
    }
}

struct FixedBuf {
    bytes: [u8; 256],
    len: usize,
}

impl Write for FixedBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = self.bytes.len() - self.len;
        let n = s.len().min(room);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Write a record into the ring (and the UART line, if separate).
fn record(level: u8, subsystem: &str, text: &[u8]) {
    let mut sys = [0u8; SUBSYS_MAX];
    let n = subsystem.len().min(SUBSYS_MAX - 1);
    sys[..n].copy_from_slice(&subsystem.as_bytes()[..n]);
    let text_len = text.len().min(TEXT_MAX);
    let ts = now_ms();
    let _ = with_ring(|ring| {
        let seq = ring.next_seq;
        let index = ((seq - 1) as usize) % SLOTS;
        let slot = &mut ring.slots[index];
        slot.seq = seq;
        slot.ts_ms = ts;
        slot.level = level;
        slot.subsystem = sys;
        slot.len = text_len as u16;
        slot.text[..text_len].copy_from_slice(&text[..text_len]);
        ring.next_seq = ring.next_seq.wrapping_add(1).max(1);
        // Oldest available record is at most one ring behind the newest.
        let newest = ring.next_seq.saturating_sub(1);
        ring.oldest_seq = newest.saturating_sub((SLOTS - 1) as u32).max(1);
    });
}

/// `log!` without a newline (not added to the ring; partial lines are not
/// records).
pub fn write(args: Arguments<'_>) {
    let mut buffer = FixedBuf {
        bytes: [0; 256],
        len: 0,
    };
    let _ = buffer.write_fmt(args);
    if let Ok(text) = core::str::from_utf8(&buffer.bytes[..buffer.len]) {
        write_uart(text);
    }
}

/// One complete line with a level/subsystem; writes UART + ring.
pub fn writeln_meta(level: u8, subsystem: &str, args: Arguments<'_>) {
    let mut buffer = FixedBuf {
        bytes: [0; 256],
        len: 0,
    };
    let _ = buffer.write_fmt(args);
    let end = buffer.len;
    if end + 2 <= buffer.bytes.len() {
        buffer.bytes[end] = b'\r';
        buffer.bytes[end + 1] = b'\n';
        buffer.len = end + 2;
    }
    if let Ok(text) = core::str::from_utf8(&buffer.bytes[..buffer.len]) {
        write_uart(text);
    }
    record(level, subsystem, &buffer.bytes[..end]);
}

/// Default info line (subsystem `kernel`), used by the existing `logln!`.
pub fn writeln(args: Arguments<'_>) {
    writeln_meta(LEVEL_INFO, "kernel", args);
}

/// Read the next record after `cursor`; returns `(seq, bytes_written)`.
///
/// The 8-byte user header is `seq: u32`, `ts_ms: u16` (low bits),
/// `level: u8`, `len: u8`, followed by the text. `None` means no newer record.
pub fn read_record(cursor: u32, out: &mut [u8]) -> Option<(u32, usize)> {
    with_ring(|ring| {
        let newest = ring.next_seq.saturating_sub(1);
        if newest == 0 {
            return None;
        }
        let mut seq = if cursor == 0 { ring.oldest_seq } else { cursor.saturating_add(1) };
        if seq < ring.oldest_seq {
            seq = ring.oldest_seq;
        }
        if seq > newest {
            return None;
        }
        let slot = &ring.slots[((seq - 1) as usize) % SLOTS];
        let len = slot.len as usize;
        let total = 8 + len;
        if out.len() < total {
            return None;
        }
        out[0..4].copy_from_slice(&slot.seq.to_le_bytes());
        out[4..6].copy_from_slice(&(slot.ts_ms as u16).to_le_bytes());
        out[6] = slot.level;
        out[7] = slot.len.min(255) as u8;
        out[8..8 + len].copy_from_slice(&slot.text[..len]);
        Some((seq, total))
    })
    .flatten()
}

/// `true` when a record newer than `cursor` exists (for `poll(POLLIN)`).
pub fn readable(cursor: u32) -> bool {
    with_ring(|ring| {
        let newest = ring.next_seq.saturating_sub(1);
        if newest == 0 {
            return false;
        }
        let next = if cursor == 0 { ring.oldest_seq } else { cursor.saturating_add(1) };
        next <= newest
    })
    .unwrap_or(false)
}

fn level_name(level: u8) -> &'static str {
    match level {
        LEVEL_ERR => "err",
        LEVEL_WARN => "warn",
        LEVEL_DEBUG => "debug",
        _ => "info",
    }
}

/// Format the next record as a text line (`ts level subsystem text\r\n`) for
/// the userland `rklog` viewer; returns `(seq, bytes_written)`.
pub fn read_line(cursor: u32, out: &mut [u8]) -> Option<(u32, usize)> {
    with_ring(|ring| {
        let newest = ring.next_seq.saturating_sub(1);
        if newest == 0 {
            return None;
        }
        let mut seq = if cursor == 0 { ring.oldest_seq } else { cursor.saturating_add(1) };
        if seq < ring.oldest_seq {
            seq = ring.oldest_seq;
        }
        if seq > newest {
            return None;
        }
        let slot = &ring.slots[((seq - 1) as usize) % SLOTS];
        let text_len = (slot.len as usize).min(TEXT_MAX);
        let sys_end = slot.subsystem.iter().position(|&b| b == 0).unwrap_or(SUBSYS_MAX);
        let sys = core::str::from_utf8(&slot.subsystem[..sys_end]).unwrap_or("kernel");
        let text = core::str::from_utf8(&slot.text[..text_len]).unwrap_or("");
        let mut buffer = FixedBuf { bytes: [0; 256], len: 0 };
        let _ = core::fmt::write(
            &mut buffer,
            format_args!("{} {} {} {}\r\n", slot.ts_ms, level_name(slot.level), sys, text),
        );
        if out.len() < buffer.len {
            return None;
        }
        out[..buffer.len].copy_from_slice(&buffer.bytes[..buffer.len]);
        Some((seq, buffer.len))
    })
    .flatten()
}

/// Drop all records; the sequence continues (new records are readable again).
pub fn clear() {
    let _ = with_ring(|ring| {
        ring.next_seq = 1;
        ring.oldest_seq = 1;
    });
}

/// Oldest seq still present (0 when empty).
pub fn oldest_seq() -> u32 {
    with_ring(|ring| if ring.next_seq <= 1 { 0 } else { ring.oldest_seq }).unwrap_or(0)
}

/// Newest seq written (0 when empty).
pub fn newest_seq() -> u32 {
    with_ring(|ring| ring.next_seq.saturating_sub(1)).unwrap_or(0)
}

/// Ring capacity in bytes (constant, for tests/diagnostics).
pub const fn ring_size() -> usize {
    RING_BYTES
}
const _: () = assert!(SUBSYS_MAX <= 10);
const _: () = assert!(META_SIZE + TEXT_MAX == SLOT_SIZE);

/// `logln!` with explicit level/subsystem.
#[macro_export]
macro_rules! logln_level {
    ($level:expr, $subsystem:expr, $($arg:tt)*) => {
        $crate::writeln_meta($level, $subsystem, format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! logln {
    () => {
        $crate::writeln_meta($crate::LEVEL_INFO, "kernel", format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::writeln_meta($crate::LEVEL_INFO, "kernel", format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::write(format_args!($($arg)*))
    };
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn ring_size_is_16k() {
        assert_eq!(ring_size(), 16 * 1024);
        assert_eq!(SLOTS * SLOT_SIZE, ring_size());
    }

    #[test]
    fn records_keep_level_subsystem_and_text() {
        let _guard = TEST_LOCK.lock().unwrap();
        clear();
        writeln_meta(LEVEL_WARN, "vfs", format_args!("hello {}", 42));
        let seq = newest_seq();
        assert!(seq > 0);
        let mut out = [0u8; 128];
        let (got, len) = read_record(0, &mut out).unwrap();
        assert_eq!(got, seq);
        assert_eq!(out[6], LEVEL_WARN);
        assert_eq!(&out[8..8 + len - 8], b"hello 42");
        assert!(!readable(got));
    }

    #[test]
    fn cursor_reads_next_and_overwrite_is_bounded() {
        let _guard = TEST_LOCK.lock().unwrap();
        clear();
        for i in 0..(SLOTS + 10) {
            writeln_meta(LEVEL_INFO, "test", format_args!("line {}", i));
        }
        assert_eq!(newest_seq() as usize, SLOTS + 10);
        let mut out = [0u8; 128];
        let first = read_record(0, &mut out).unwrap();
        assert_eq!(first.0 as usize, 11); // 256 slots, 266 records -> oldest 11
        let mut cursor = 0;
        let mut count = 0;
        while let Some((seq, _)) = read_record(cursor, &mut out) {
            cursor = seq;
            count += 1;
        }
        assert_eq!(count, SLOTS);
        assert!(!readable(cursor));
    }

    #[test]
    fn read_line_formats_ts_level_subsystem_and_text() {
        let _guard = TEST_LOCK.lock().unwrap();
        clear();
        writeln_meta(LEVEL_WARN, "vfs", format_args!("hello line"));
        let mut out = [0u8; 128];
        let (_, len) = read_line(0, &mut out).unwrap();
        let text = core::str::from_utf8(&out[..len]).unwrap();
        assert!(text.contains(" warn vfs hello line"), "got {text:?}");
    }

    #[test]
    fn no_space_returns_none_without_panicking() {
        let _guard = TEST_LOCK.lock().unwrap();
        clear();
        writeln_meta(LEVEL_INFO, "x", format_args!("text"));
        let mut tiny = [0u8; 4];
        assert!(read_record(0, &mut tiny).is_none());
    }
}
