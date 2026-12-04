//! Host tests for the thread/TLS wrappers (`clone_thread`, TPIDR_EL0).
//!
//! Host builds route syscalls through the mock dispatcher and keep `TPIDR_EL0`
//! in a process-global cell (see `rkos_sys::thread::set_tls`), so the tests are
//! serialized.

use std::sync::Mutex;

use rkos_sys::errno::Errno;
use rkos_sys::thread;

static LOCK: Mutex<()> = Mutex::new(());

/// Thread entry point for the host `clone_thread` fallback (never runs).
unsafe extern "C" fn never_start(_arg: *mut u8) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[test]
fn tls_pointer_roundtrips() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = thread::get_tls();
    // A page-aligned fake block address, like the PAL's TLS block.
    thread::set_tls(0x1234_5000);
    assert_eq!(thread::get_tls(), 0x1234_5000);
    thread::set_tls(saved);
    assert_eq!(thread::get_tls(), saved);
}

#[test]
fn clone_thread_is_enosys_on_the_host() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut word = 0u32;
    // SAFETY: the host fallback never dereferences stack/arg; it only reports
    // that address spaces cannot be shared on x86_64.
    let result = unsafe {
        thread::clone_thread(
            0,
            0,
            &mut word,
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            never_start,
        )
    };
    assert_eq!(result.unwrap_err(), Errno::ENOSYS);
}

#[test]
fn exit_thread_never_returns_on_the_host() {
    // Not called: the host implementation spins forever after the (unreachable)
    // syscall. Existence + signature is checked at compile time.
    let _entry: fn(i32) -> ! = thread::exit_thread;
}
