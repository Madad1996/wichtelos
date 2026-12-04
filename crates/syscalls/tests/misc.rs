//! Basic syscalls: I/O, identity, clocks, `uname`/`sysinfo`, randomness,
//! futex, TTY ioctls, descriptor plumbing and the minimal signal layer.

mod common;

use std::panic::{catch_unwind, AssertUnwindSafe};

use common::*;
use rkos_linux_abi::{Errno, NR};
use rkos_syscalls::misc::{
    current_sigmask, last_sigaction_flags, AT_FDCWD, CLOCK_MONOTONIC, CLOCK_REALTIME, F_GETFD,
    F_GETFL, F_SETFD, F_SETFL, O_CLOEXEC, SYSINFO_TOTAL_RAM, TCGETS, TCSETS, TIMER_ABSTIME,
};
use rkos_syscalls::HEAP_BASE;

const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;

#[test]
fn write_reaches_the_console_buffer() {
    let mut h = Harness::new();
    let buf = h.put_str("hello");

    assert_eq!(h.call(NR::write, [1, buf, 5, 0, 0, 0]), Ok(5));
    assert_eq!(h.console.out, b"hello");

    // fd 0 and 2 also go to the console in this layer.
    assert_eq!(h.call(NR::write, [0, buf, 2, 0, 0, 0]), Ok(2));
    assert_eq!(h.call(NR::write, [2, buf, 1, 0, 0, 0]), Ok(1));
    assert_eq!(h.console.out, b"helloheh");
}

#[test]
fn write_rejects_invalid_user_pointers() {
    let mut h = Harness::new();
    assert_eq!(
        h.call(NR::write, [1, u64::MAX, 5, 0, 0, 0]),
        Err(Errno::Fault)
    );

    let one_past_end = MEM_BASE + MEM_SIZE as u64 - 3;
    assert_eq!(
        h.call(NR::write, [1, one_past_end, 5, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert!(h.console.out.is_empty(), "no bytes may be written");

    // Zero count never touches user memory.
    assert_eq!(h.call(NR::write, [1, u64::MAX, 0, 0, 0, 0]), Ok(0));
    // Bad descriptor is reported before the buffer is examined.
    assert_eq!(
        h.call(NR::write, [99, u64::MAX, 4, 0, 0, 0]),
        Err(Errno::BadF)
    );
}

#[test]
fn write_goes_through_the_file_table_for_regular_fds() {
    let mut h = Harness::new();
    let fd = h.files.add_file(b"");
    let buf = h.put_str("abc");

    assert_eq!(h.call(NR::write, [fd as u64, buf, 3, 0, 0, 0]), Ok(3));
    assert_eq!(h.files.file(fd).data, b"abc");
}

#[test]
fn read_console_and_files() {
    let mut h = Harness::new();
    h.console.input.extend_from_slice(b"abc");

    let console_buf = h.user_buf(8);
    assert_eq!(h.call(NR::read, [0, console_buf, 8, 0, 0, 0]), Ok(3));
    assert_eq!(h.get(console_buf, 3), b"abc");
    // Nothing left -> EOF.
    assert_eq!(h.call(NR::read, [0, console_buf, 8, 0, 0, 0]), Ok(0));

    let fd = h.files.add_file(b"file-content");
    let file_buf = h.user_buf(4);
    assert_eq!(h.call(NR::read, [fd as u64, file_buf, 4, 0, 0, 0]), Ok(4));
    assert_eq!(h.get(file_buf, 4), b"file");
    let rest_buf = h.user_buf(16);
    assert_eq!(h.call(NR::read, [fd as u64, rest_buf, 16, 0, 0, 0]), Ok(8));
    assert_eq!(h.get(rest_buf, 8), b"-content");

    assert_eq!(
        h.call(NR::read, [0, u64::MAX, 4, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert_eq!(
        h.call(NR::read, [99, console_buf, 4, 0, 0, 0]),
        Err(Errno::BadF)
    );
}

#[test]
fn process_identity_syscalls() {
    let mut h = Harness::new();
    assert_eq!(h.call0(NR::getpid), Ok(PID as u64));
    assert_eq!(h.call0(NR::getppid), Ok(PPID as u64));
    assert_eq!(h.call0(NR::gettid), Ok(PID as u64));
    assert_eq!(h.call0(NR::getuid), Ok(0));
    assert_eq!(h.call0(NR::geteuid), Ok(0));
    assert_eq!(h.call0(NR::getgid), Ok(0));
    assert_eq!(h.call0(NR::getegid), Ok(0));
    assert_eq!(h.call0(NR::set_tid_address), Ok(PID as u64));
    assert_eq!(
        h.call(NR::set_robust_list, [0xDEAD_BEEF, 24, 0, 0, 0, 0]),
        Ok(0)
    );
    assert_eq!(h.call0(NR::sched_yield), Ok(0));
    assert_eq!(h.proc.yields, 1);
}

#[test]
fn exit_delegates_to_the_process_api() {
    let mut h = Harness::new();
    let result = catch_unwind(AssertUnwindSafe(|| h.call(NR::exit, [7, 0, 0, 0, 0, 0])));
    assert!(result.is_err(), "proc.exit is not allowed to return");
    assert_eq!(h.proc.exit_code, Some(7));

    let mut h = Harness::new();
    let result = catch_unwind(AssertUnwindSafe(|| {
        h.call(NR::exit_group, [9, 0, 0, 0, 0, 0])
    }));
    assert!(result.is_err(), "proc.exit_group is not allowed to return");
    assert_eq!(h.proc.exit_group_code, Some(9));
}

#[test]
fn uname_reports_linux_aarch64() {
    let mut h = Harness::new();
    let addr = h.user_buf(6 * 65);
    assert_eq!(h.call(NR::uname, [addr, 0, 0, 0, 0, 0]), Ok(0));

    let bytes = h.get(addr, 6 * 65);
    let field = |index: usize| -> &str {
        let start = index * 65;
        std::str::from_utf8(&bytes[start..start + 65])
            .expect("uname fields are ASCII")
            .trim_end_matches('\0')
    };
    assert_eq!(field(0), "Linux");
    assert_eq!(field(1), "rkos");
    assert_eq!(field(2), "0.2.0-rkos");
    assert_eq!(field(3), "#1 rkos 0.2.0-rkos");
    assert_eq!(field(4), "aarch64");
    assert_eq!(field(5), "(none)");

    assert_eq!(h.call(NR::uname, [0, 0, 0, 0, 0, 0]), Err(Errno::Fault));
}

#[test]
fn clock_gettime_and_clock_getres() {
    let mut h = Harness::new();
    let tp = h.user_buf(16);

    assert_eq!(
        h.call(NR::clock_gettime, [CLOCK_REALTIME as u64, tp, 0, 0, 0, 0]),
        Ok(0)
    );
    let realtime = h.get(tp, 16);
    assert_eq!(read_i64(&realtime, 0), 1_700_000_000);
    assert_eq!(read_i64(&realtime, 8), 123_000_000);

    assert_eq!(
        h.call(NR::clock_gettime, [CLOCK_MONOTONIC as u64, tp, 0, 0, 0, 0]),
        Ok(0)
    );
    let monotonic = h.get(tp, 16);
    assert_eq!(read_i64(&monotonic, 0), 1_700_000_000);
    assert_eq!(read_i64(&monotonic, 8), 123_000_000);

    assert_eq!(
        h.call(NR::clock_gettime, [99, tp, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::clock_gettime, [0, 0, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );

    assert_eq!(
        h.call(NR::clock_getres, [CLOCK_MONOTONIC as u64, tp, 0, 0, 0, 0]),
        Ok(0)
    );
    let resolution = h.get(tp, 16);
    assert_eq!(read_i64(&resolution, 0), 0);
    assert_eq!(read_i64(&resolution, 8), 1_000_000);
    assert_eq!(
        h.call(NR::clock_getres, [0, 0, 0, 0, 0, 0]),
        Ok(0),
        "NULL resolution pointer is legal"
    );
}

#[test]
fn nanosleep_uses_the_process_api() {
    let mut h = Harness::new();
    let req = h.user_buf(16);

    h.put(req, &timespec(0, 1_500_000));
    assert_eq!(h.call(NR::nanosleep, [req, 0, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.proc.sleeps, vec![2]);

    h.put(req, &timespec(0, 1_000_000_000));
    assert_eq!(
        h.call(NR::nanosleep, [req, 0, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    h.put(req, &timespec(-1, 0));
    assert_eq!(
        h.call(NR::nanosleep, [req, 0, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
}

#[test]
fn clock_nanosleep_relative_and_absolute() {
    let mut h = Harness::new();
    let req = h.user_buf(16);

    h.put(req, &timespec(0, 5_000_000));
    assert_eq!(
        h.call(
            NR::clock_nanosleep,
            [CLOCK_MONOTONIC as u64, 0, req, 0, 0, 0]
        ),
        Ok(0)
    );
    assert_eq!(h.proc.sleeps, vec![5]);

    // Absolute deadline in the past: no sleep.
    h.put(req, &timespec((EPOCH_MS / 1000) as i64 - 1, 0));
    assert_eq!(
        h.call(
            NR::clock_nanosleep,
            [CLOCK_MONOTONIC as u64, TIMER_ABSTIME, req, 0, 0, 0]
        ),
        Ok(0)
    );
    assert_eq!(h.proc.sleeps, vec![5]);

    // Absolute deadline 100 ms in the future.
    let target = EPOCH_MS + 100;
    h.put(
        req,
        &timespec((target / 1000) as i64, ((target % 1000) * 1_000_000) as i64),
    );
    assert_eq!(
        h.call(
            NR::clock_nanosleep,
            [CLOCK_REALTIME as u64, TIMER_ABSTIME, req, 0, 0, 0]
        ),
        Ok(0)
    );
    assert_eq!(h.proc.sleeps, vec![5, 100]);

    assert_eq!(
        h.call(NR::clock_nanosleep, [99, 0, req, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(
            NR::clock_nanosleep,
            [CLOCK_MONOTONIC as u64, 2, req, 0, 0, 0]
        ),
        Err(Errno::Inval)
    );
}

#[test]
fn gettimeofday_fills_timeval_and_timezone() {
    let mut h = Harness::new();
    let tv = h.user_buf(16);
    let tz = h.user_buf(8);

    assert_eq!(h.call(NR::gettimeofday, [tv, tz, 0, 0, 0, 0]), Ok(0));
    let time = h.get(tv, 16);
    assert_eq!(read_i64(&time, 0), 1_700_000_000);
    assert_eq!(read_i64(&time, 8), 123_000);
    assert_eq!(h.get(tz, 8), [0u8; 8]);

    assert_eq!(h.call(NR::gettimeofday, [0, 0, 0, 0, 0, 0]), Ok(0));
    assert_eq!(
        h.call(NR::gettimeofday, [u64::MAX, 0, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
}

#[test]
fn sysinfo_reports_uptime_ram_and_one_process() {
    let mut h = Harness::new();
    h.call(NR::brk, [HEAP_BASE + 0x2000, 0, 0, 0, 0, 0])
        .unwrap();
    let info = h.user_buf(112);

    assert_eq!(h.call(NR::sysinfo, [info, 0, 0, 0, 0, 0]), Ok(0));
    let data = h.get(info, 112);
    assert_eq!(read_u64(&data, 0), 1_700_000_000);
    assert_eq!(read_u64(&data, 32), SYSINFO_TOTAL_RAM);
    assert_eq!(read_u64(&data, 40), SYSINFO_TOTAL_RAM - 0x2000);
    assert_eq!(read_u16(&data, 80), 1);
    assert_eq!(read_u32(&data, 104), 1);

    assert_eq!(h.call(NR::sysinfo, [0, 0, 0, 0, 0, 0]), Err(Errno::Fault));
}

#[test]
fn getrandom_fills_buffers_and_validates_arguments() {
    let mut h = Harness::new();
    let buf = h.user_buf(64);

    assert_eq!(h.call(NR::getrandom, [buf, 64, 0, 0, 0, 0]), Ok(64));
    let first = h.get(buf, 64);
    assert!(first.iter().any(|&byte| byte != 0), "random bytes are zero");

    assert_eq!(h.call(NR::getrandom, [buf, 64, 0, 0, 0, 0]), Ok(64));
    let second = h.get(buf, 64);
    assert_ne!(first, second, "two getrandom calls returned the same bytes");

    assert_eq!(
        h.call(NR::getrandom, [buf, 8, 8, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::getrandom, [u64::MAX, 8, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert_eq!(h.call(NR::getrandom, [buf, 0, 0, 0, 0, 0]), Ok(0));
}

#[test]
fn prlimit64_reports_infinity() {
    let mut h = Harness::new();
    let old = h.user_buf(16);

    assert_eq!(h.call(NR::prlimit64, [0, 0, 0, old, 0, 0]), Ok(0));
    let limits = h.get(old, 16);
    assert_eq!(read_u64(&limits, 0), u64::MAX);
    assert_eq!(read_u64(&limits, 8), u64::MAX);
    assert_eq!(h.call(NR::prlimit64, [0, 0, 0, 0, 0, 0]), Ok(0));
}

#[test]
fn futex_wait_and_wake() {
    let mut h = Harness::new();
    let word = h.user_buf(4);
    h.put(word, &1u32.to_le_bytes());

    // Value matches -> sleep 1 ms, then EAGAIN (nobody can wake us).
    assert_eq!(h.call(NR::futex, [word, 0, 1, 0, 0, 0]), Err(Errno::Again));
    assert_eq!(h.proc.sleeps, vec![1]);

    // Value differs -> EAGAIN immediately, no sleep.
    assert_eq!(h.call(NR::futex, [word, 0, 2, 0, 0, 0]), Err(Errno::Again));
    assert_eq!(h.proc.sleeps, vec![1]);

    assert_eq!(h.call(NR::futex, [word, 1, 1, 0, 0, 0]), Ok(0));
    assert_eq!(
        h.call(NR::futex, [word + 1, 0, 1, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(h.call(NR::futex, [0, 0, 1, 0, 0, 0]), Err(Errno::Inval));
    assert_eq!(
        h.call(NR::futex, [word, 99, 1, 0, 0, 0]),
        Err(Errno::NotSupp)
    );
}

#[test]
fn ioctl_answers_tcgets_and_tcsets() {
    let mut h = Harness::new();
    let termios = h.user_buf(36);

    assert_eq!(
        h.call(NR::ioctl, [0, TCGETS as u64, termios, 0, 0, 0]),
        Ok(0)
    );
    let data = h.get(termios, 36);
    assert_ne!(read_u32(&data, 12) & 0x0002, 0, "ICANON should be set");
    assert_eq!(data[17 + 6], 1, "VMIN should be 1");

    h.put(termios, &[0x11u8; 36]);
    assert_eq!(
        h.call(NR::ioctl, [1, TCSETS as u64, termios, 0, 0, 0]),
        Ok(0)
    );

    assert_eq!(
        h.call(NR::ioctl, [1, 0x1234, termios, 0, 0, 0]),
        Err(Errno::NotTy)
    );
    assert_eq!(
        h.call(NR::ioctl, [99, TCGETS as u64, termios, 0, 0, 0]),
        Err(Errno::BadF)
    );
    assert_eq!(
        h.call(NR::ioctl, [0, TCGETS as u64, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
}

#[test]
fn fcntl_get_and_set_flags() {
    let mut h = Harness::new();
    assert_eq!(h.call(NR::fcntl, [0, F_GETFD as u64, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.call(NR::fcntl, [0, F_SETFD as u64, 1, 0, 0, 0]), Ok(0));
    assert_eq!(h.call(NR::fcntl, [0, F_GETFL as u64, 0, 0, 0, 0]), Ok(2));
    assert_eq!(h.call(NR::fcntl, [0, F_SETFL as u64, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.call(NR::fcntl, [0, 99, 0, 0, 0, 0]), Err(Errno::Inval));
    assert_eq!(
        h.call(NR::fcntl, [99, F_GETFD as u64, 0, 0, 0, 0]),
        Err(Errno::BadF)
    );

    let fd = h.files.add_file(b"x");
    let new_fd = h
        .call(NR::fcntl, [fd as u64, 0, 0, 0, 0, 0])
        .expect("F_DUPFD failed");
    assert!(new_fd > 2);
}

#[test]
fn dup_and_dup3() {
    let mut h = Harness::new();
    let fd = h.files.add_file(b"abc");

    let copy_fd = h.call(NR::dup, [fd as u64, 0, 0, 0, 0, 0]).unwrap();
    assert_eq!(copy_fd, 4);
    assert_eq!(h.files.file(copy_fd as i32).data, b"abc");

    assert_eq!(h.call(NR::dup3, [fd as u64, 10, 0, 0, 0, 0]), Ok(10));
    assert_eq!(
        h.call(NR::dup3, [fd as u64, 11, O_CLOEXEC, 0, 0, 0]),
        Ok(11)
    );
    assert_eq!(
        h.call(NR::dup3, [fd as u64, fd as u64, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::dup3, [fd as u64, 12, 1, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(h.call(NR::dup3, [99, 12, 0, 0, 0, 0]), Err(Errno::BadF));
    assert_eq!(h.call(NR::dup, [99, 0, 0, 0, 0, 0]), Err(Errno::BadF));
}

#[test]
fn pipe2_returns_two_descriptors() {
    let mut h = Harness::new();
    let fds = h.user_buf(8);
    assert_eq!(h.call(NR::pipe2, [fds, 0, 0, 0, 0, 0]), Ok(0));
    let raw = h.get(fds, 8);
    let read_fd = read_u32(&raw, 0) as i32;
    let write_fd = read_u32(&raw, 4) as i32;
    assert!(read_fd >= 3 && write_fd >= 3);
    assert_ne!(read_fd, write_fd);

    assert_eq!(h.call(NR::pipe2, [fds, 1, 0, 0, 0, 0]), Err(Errno::Inval));
    assert_eq!(h.call(NR::pipe2, [0, 0, 0, 0, 0, 0]), Err(Errno::Fault));
}

#[test]
fn getdents64_copies_directory_records() {
    let mut h = Harness::new();
    let entries = [0xABu8; 48];
    let fd = h.files.add_dir(&entries);
    let buffer = h.user_buf(64);

    assert_eq!(
        h.call(NR::getdents64, [fd as u64, buffer, 64, 0, 0, 0]),
        Ok(48)
    );
    assert_eq!(h.get(buffer, 48), entries);
    // End of directory.
    assert_eq!(
        h.call(NR::getdents64, [fd as u64, buffer, 64, 0, 0, 0]),
        Ok(0)
    );
    // Errors: NULL buffer / zero count.
    assert_eq!(
        h.call(NR::getdents64, [fd as u64, 0, 64, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert_eq!(
        h.call(NR::getdents64, [fd as u64, buffer, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    // Regular file is not a directory.
    let file = h.files.add_file(b"x");
    assert_eq!(
        h.call(NR::getdents64, [file as u64, buffer, 64, 0, 0, 0]),
        Err(Errno::NotTy)
    );
}

#[test]
fn open_close_and_lseek() {
    let mut h = Harness::new();
    let path = h.put_str("/etc/passwd");
    assert_eq!(
        h.call(NR::openat, [AT_FDCWD as u64, path, 0, 0, 0, 0]),
        Ok(3)
    );
    assert_eq!(h.files.opened, vec!["/etc/passwd".to_string()]);

    let empty = h.put_str("");
    assert_eq!(
        h.call(NR::openat, [AT_FDCWD as u64, empty, 0, 0, 0, 0]),
        Err(Errno::NoEnt)
    );
    assert_eq!(
        h.call(NR::openat, [(-200i64) as u64, path, 0, 0, 0, 0]),
        Err(Errno::BadF)
    );
    assert_eq!(
        h.call(NR::openat, [AT_FDCWD as u64, u64::MAX, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );

    let fd = h.files.add_file(b"abcdef");
    assert_eq!(h.call(NR::lseek, [fd as u64, 2, SEEK_SET, 0, 0, 0]), Ok(2));
    assert_eq!(h.call(NR::lseek, [fd as u64, 0, SEEK_CUR, 0, 0, 0]), Ok(2));
    assert_eq!(
        h.call(NR::lseek, [fd as u64, (-1i64) as u64, SEEK_END, 0, 0, 0]),
        Ok(5)
    );
    assert_eq!(
        h.call(NR::lseek, [fd as u64, 0, 9, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::lseek, [0, 0, SEEK_SET, 0, 0, 0]),
        Err(Errno::SPipe)
    );

    assert_eq!(h.call(NR::close, [fd as u64, 0, 0, 0, 0, 0]), Ok(0));
    assert!(h.files.slots[fd as usize].is_none());
    assert_eq!(
        h.call(NR::close, [fd as u64, 0, 0, 0, 0, 0]),
        Err(Errno::BadF)
    );
    assert_eq!(
        h.call(NR::close, [u64::MAX, 0, 0, 0, 0, 0]),
        Err(Errno::BadF)
    );
}

#[test]
fn fsync_and_fdatasync_flush_the_descriptor() {
    let mut h = Harness::new();
    let fd = h.files.add_file(b"data");

    assert_eq!(h.call(NR::fsync, [fd as u64, 0, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.call(NR::fdatasync, [fd as u64, 0, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.files.fsynced, vec![fd, fd]);

    assert_eq!(
        h.call(NR::fsync, [(-1i64) as u64, 0, 0, 0, 0, 0]),
        Err(Errno::BadF)
    );
    assert_eq!(h.call(NR::fsync, [99, 0, 0, 0, 0, 0]), Err(Errno::BadF));
    assert_eq!(h.files.fsynced, vec![fd, fd]);
}

#[test]
fn mkdirat_creates_a_directory_via_the_table() {
    let mut h = Harness::new();
    let path = h.put_str("/tmp/rkos");

    assert_eq!(
        h.call(NR::mkdirat, [AT_FDCWD as u64, path, 0o755, 0, 0, 0]),
        Ok(0)
    );
    assert_eq!(
        h.files.mkdirs,
        vec![("/tmp/rkos".to_string(), 0o755)]
    );

    // Only AT_FDCWD is resolvable; a descriptor-relative path is unsupported.
    assert_eq!(
        h.call(NR::mkdirat, [3, path, 0o755, 0, 0, 0]),
        Err(Errno::NotSupp)
    );
    assert_eq!(
        h.call(NR::mkdirat, [(-200i64) as u64, path, 0o755, 0, 0, 0]),
        Err(Errno::BadF)
    );
    let empty = h.put_str("");
    assert_eq!(
        h.call(NR::mkdirat, [AT_FDCWD as u64, empty, 0o755, 0, 0, 0]),
        Err(Errno::NoEnt)
    );
    assert_eq!(
        h.call(NR::mkdirat, [AT_FDCWD as u64, u64::MAX, 0o755, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert_eq!(h.files.mkdirs.len(), 1);
}

#[test]
fn signal_syscalls_are_minimal_but_well_formed() {
    let mut h = Harness::new();

    let act = h.user_buf(32);
    let mut act_bytes = [0u8; 32];
    act_bytes[..8].copy_from_slice(&1u64.to_le_bytes()); // handler
    act_bytes[8..16].copy_from_slice(&0x0400_0000u64.to_le_bytes()); // flags
    h.put(act, &act_bytes);
    let old = h.user_buf(32);

    assert_eq!(h.call(NR::rt_sigaction, [2, act, old, 8, 0, 0]), Ok(0));
    assert_eq!(last_sigaction_flags(), 0x0400_0000);
    assert_eq!(h.get(old, 32), [0u8; 32]);
    assert_eq!(
        h.call(NR::rt_sigaction, [2, act, old, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::rt_sigaction, [0, act, old, 8, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::rt_sigaction, [65, act, old, 8, 0, 0]),
        Err(Errno::Inval)
    );

    let set = h.user_buf(8);
    let previous = h.user_buf(8);
    h.put(set, &5u64.to_le_bytes());
    assert_eq!(
        h.call(NR::rt_sigprocmask, [0, set, previous, 8, 0, 0]),
        Ok(0)
    );
    assert_eq!(current_sigmask(), 5);
    assert_eq!(h.get(previous, 8), [0u8; 8]);

    h.put(set, &2u64.to_le_bytes());
    assert_eq!(h.call(NR::rt_sigprocmask, [2, set, 0, 8, 0, 0]), Ok(0));
    assert_eq!(current_sigmask(), 2);
    assert_eq!(h.call(NR::rt_sigprocmask, [1, set, 0, 8, 0, 0]), Ok(0));
    assert_eq!(current_sigmask(), 0);
    assert_eq!(
        h.call(NR::rt_sigprocmask, [3, 0, 0, 8, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::rt_sigprocmask, [0, 0, 0, 4, 0, 0]),
        Err(Errno::Inval)
    );

    assert_eq!(h.call0(NR::rt_sigreturn), Ok(0));
}
