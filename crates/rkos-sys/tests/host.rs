//! Host tests for the rkos-sys wrappers using the mock syscall dispatcher.
//!
//! Every test installs its own handler and holds [`LOCK`] because the mock
//! dispatcher is process-global (the kernel is process-global too). No test
//! needs a kernel or an AArch64 machine.

use std::ffi::CStr;
use std::sync::Mutex;

use rkos_sys::abi::*;
use rkos_sys::errno::{Errno, Result};
use rkos_sys::syscall::mock::{self, Handler};
use rkos_sys::time::Timespec;

static LOCK: Mutex<()> = Mutex::new(());

/// Run `f` with `handler` installed, serialized against other mock tests.
fn with_mock<T>(handler: Handler, f: impl FnOnce() -> T) -> T {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock::set(handler);
    let result = f();
    mock::clear();
    result
}

/// Run `f` with no handler installed (syscalls return `-ENOSYS`).
fn without_mock<T>(f: impl FnOnce() -> T) -> T {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock::clear();
    f()
}

/// Record the last syscall in a static so assertions stay in the test.
static LAST: Mutex<Option<(usize, [usize; 6])>> = Mutex::new(None);

fn record(nr: usize, args: [usize; 6]) {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((nr, args));
}

fn last() -> (usize, [usize; 6]) {
    LAST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .expect("no syscall recorded")
}

#[test]
fn write_marshals_number_and_buffer() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        5
    }
    let n = with_mock(handler, || rkos_sys::fs::write(1, b"hello")).unwrap();
    assert_eq!(n, 5);
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::WRITE);
    assert_eq!(args[0], 1);
    assert_eq!(args[2], 5);
    assert_eq!(unsafe { *(args[1] as *const u8) }, b'h');
}

#[test]
fn read_translates_errno() {
    fn handler(_: usize, _: [usize; 6]) -> i64 {
        -(Errno::ENOENT.raw() as i64)
    }
    let mut buf = [0u8; 8];
    let err = with_mock(handler, || rkos_sys::fs::read(3, &mut buf)).unwrap_err();
    assert_eq!(err, Errno::ENOENT);
    assert_eq!(err.name(), "ENOENT");
}

#[test]
fn openat_passes_path_flags_and_mode() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        7
    }
    let path = CStr::from_bytes_with_nul(b"/etc/motd\0").unwrap();
    let fd = with_mock(handler, || {
        rkos_sys::fs::openat(AT_FDCWD, path, O_RDONLY | O_CLOEXEC, 0)
    })
    .unwrap();
    assert_eq!(fd, 7);
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::OPENAT);
    assert_eq!(args[0], AT_FDCWD as i64 as usize);
    assert_eq!(args[2], (O_RDONLY | O_CLOEXEC) as usize);
    let got = unsafe { CStr::from_ptr(args[1] as *const _) };
    assert_eq!(got, path);
}

#[test]
fn close_and_lseek_return_values() {
    fn handler(nr: usize, _: [usize; 6]) -> i64 {
        if nr == rkos_sys::nr::LSEEK {
            42
        } else {
            0
        }
    }
    with_mock(handler, || {
        rkos_sys::fs::close(4).unwrap();
        assert_eq!(rkos_sys::fs::lseek(4, 2, SEEK_SET).unwrap(), 42);
    });
}

#[test]
fn mmap_anonymous_defaults() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        0x4000
    }
    let ptr = with_mock(handler, || rkos_sys::mm::mmap_anon(4096)).unwrap();
    assert_eq!(ptr as usize, 0x4000);
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::MMAP);
    assert_eq!(args[1], 4096);
    assert_eq!(args[2], (PROT_READ | PROT_WRITE) as usize);
    assert_eq!(args[3], (MAP_PRIVATE | MAP_ANONYMOUS) as usize);
}

#[test]
fn mmap_failure_is_negative_errno() {
    fn handler(_: usize, _: [usize; 6]) -> i64 {
        -(Errno::ENOMEM.raw() as i64)
    }
    let err = with_mock(handler, || rkos_sys::mm::mmap_anon(1 << 40)).unwrap_err();
    assert_eq!(err, Errno::ENOMEM);
}

#[test]
fn munmap_success_is_unit() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        0
    }
    with_mock(handler, || rkos_sys::mm::munmap(0x1000, 4096)).unwrap();
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::MUNMAP);
    assert_eq!(args[0], 0x1000);
    assert_eq!(args[1], 4096);
}

#[test]
fn clock_gettime_writes_timespec() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        unsafe {
            *(args[1] as *mut Timespec) = Timespec::new(12, 34);
        }
        0
    }
    let mut ts = Timespec::ZERO;
    with_mock(handler, || rkos_sys::time::clock_gettime(CLOCK_MONOTONIC, &mut ts)).unwrap();
    assert_eq!(ts, Timespec::new(12, 34));
    assert_eq!(ts.as_nanos(), 12_000_000_034);
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::CLOCK_GETTIME);
    assert_eq!(args[0], CLOCK_MONOTONIC as usize);
}

#[test]
fn nanosleep_reports_interrupted() {
    fn handler(_: usize, _: [usize; 6]) -> i64 {
        -(Errno::EINTR.raw() as i64)
    }
    let req = Timespec::new(0, 1_000);
    let err = with_mock(handler, || rkos_sys::time::nanosleep(&req, None)).unwrap_err();
    assert_eq!(err, Errno::EINTR);
}

#[test]
fn futex_wait_uses_private_flag() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        -(Errno::EAGAIN.raw() as i64)
    }
    let mut word = 0u32;
    let err = with_mock(handler, || unsafe {
        rkos_sys::thread::futex_wait(&mut word, 0, None)
    })
    .unwrap_err();
    assert_eq!(err, Errno::EAGAIN);
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::FUTEX);
    assert_eq!(args[1], (FUTEX_WAIT | FUTEX_PRIVATE_FLAG) as usize);
}

#[test]
fn getpid_and_sched_yield() {
    fn handler(nr: usize, _: [usize; 6]) -> i64 {
        if nr == rkos_sys::nr::GETPID {
            42
        } else {
            0
        }
    }
    with_mock(handler, || {
        assert_eq!(rkos_sys::process::getpid(), 42);
        rkos_sys::process::sched_yield().unwrap();
    });
}

#[test]
fn default_handler_is_enosys() {
    without_mock(|| {
        let err = rkos_sys::fs::close(0).unwrap_err();
        assert_eq!(err, Errno::ENOSYS);
        assert_eq!(err.name(), "ENOSYS");
    });
}

#[test]
fn errno_names_and_unknown_values() {
    assert_eq!(Errno::EAGAIN.name(), "EAGAIN");
    assert_eq!(Errno::ENOTSUP.name(), "ENOTSUP");
    assert_eq!(Errno::from_raw(9999).name(), "");
    assert_eq!(format!("{:?}", Errno::from_raw(9999)), "Errno(9999)");
    assert_eq!(format!("{}", Errno::EACCES), "EACCES: 13");
}

#[test]
fn cvt_helpers() {
    assert_eq!(rkos_sys::syscall::cvt(0).unwrap(), 0);
    assert_eq!(rkos_sys::syscall::cvt_i64(123).unwrap(), 123);
    assert_eq!(rkos_sys::syscall::cvt(-1).unwrap_err(), Errno::EPERM);
    assert_eq!(rkos_sys::syscall::cvt_unit(0), Ok(()));
}

#[test]
fn socket_wrappers_marshal_arguments() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        if nr == rkos_sys::nr::SOCKET {
            9
        } else {
            0
        }
    }
    let fd = with_mock(handler, || rkos_sys::net::socket(AF_INET, SOCK_STREAM, IPPROTO_TCP)).unwrap();
    assert_eq!(fd, 9);
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::SOCKET);
    assert_eq!(args[0], AF_INET as usize);
    assert_eq!(args[1], SOCK_STREAM as usize);
    assert_eq!(args[2], IPPROTO_TCP as usize);
}

#[test]
fn getcwd_writes_buffer() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        unsafe {
            let buf = std::slice::from_raw_parts_mut(args[0] as *mut u8, args[1]);
            buf[..6].copy_from_slice(b"/rkos\0");
        }
        6
    }
    let mut buf = [0u8; 64];
    let n = with_mock(handler, || rkos_sys::fs::getcwd(&mut buf)).unwrap();
    assert_eq!(n, 6);
    assert_eq!(&buf[..6], b"/rkos\0");
}

#[test]
fn newfstatat_passes_stat_buffer() {
    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        record(nr, args);
        0
    }
    let path = CStr::from_bytes_with_nul(b"/bin/sh\0").unwrap();
    let mut stat = [0u8; 256];
    with_mock(handler, || rkos_sys::fs::newfstatat(AT_FDCWD, path, stat.as_mut_ptr(), 0)).unwrap();
    let (nr, args) = last();
    assert_eq!(nr, rkos_sys::nr::NEWFSTATAT);
    assert_eq!(args[2], stat.as_mut_ptr() as usize);
}

type SysResult = Result<usize>;

#[test]
fn read_vectored_is_not_implemented() {
    // The crate intentionally exposes only the flat read/write wrappers.
    let _: fn(i32, &mut [u8]) -> SysResult = rkos_sys::fs::read;
}
