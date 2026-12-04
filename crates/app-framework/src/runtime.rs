//! Freestanding startup: allocator, panic handler, log writer, native main.
use alloc::boxed::Box;
use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};
use rkos_linux_abi::abi::NR;
use rkos_surface_client::unix::UnixTransport;

use crate::App;

struct Bump {
    next: AtomicUsize,
}
#[cfg(feature = "heap-16m")]
const HEAP_SIZE: usize = 16 * 1024 * 1024;
#[cfg(not(feature = "heap-16m"))]
const HEAP_SIZE: usize = 2 * 1024 * 1024;
static mut HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];

impl Bump {
    const fn new() -> Self {
        Self {
            next: AtomicUsize::new(0),
        }
    }

    /// Bytes handed out so far (the bump allocator never gives them back).
    fn used(&self) -> usize {
        self.next.load(Ordering::Relaxed)
    }
}

unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of!(HEAP) as usize;
        let align = layout.align().max(1);
        let mut current = self.next.load(Ordering::Relaxed);
        loop {
            let aligned = (current + align - 1) & !(align - 1);
            let end = aligned.saturating_add(layout.size());
            if end > HEAP_SIZE {
                return core::ptr::null_mut();
            }
            match self.next.compare_exchange_weak(
                current,
                end,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return (base + aligned) as *mut u8,
                Err(actual) => current = actual,
            }
        }
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: core::alloc::Layout) {}
}

#[global_allocator]
static ALLOC: Bump = Bump::new();

/// Bytes the bump allocator has handed out so far (never decreases).
pub fn heap_used() -> usize {
    ALLOC.used()
}

/// Size of the app heap in bytes.
pub const fn heap_capacity() -> usize {
    HEAP_SIZE
}

/// PID of this app process (0 if the syscall fails).
fn getpid() -> u32 {
    let pid = unsafe { syscall3(NR::getpid, 0, 0, 0) };
    if pid > 0 {
        pid as u32
    } else {
        0
    }
}

unsafe fn syscall3(nr: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, options(nostack));
    }
    ret
}

pub fn start(main: fn(&mut App)) -> ! {
    rkos_log::install(log_writer);
    let transport = match UnixTransport::connect("/run/de.sock") {
        Ok(transport) => transport,
        Err(_) => exit(10),
    };
    // The compositor uses the PID to close this app's windows if it dies
    // without a clean DESTROY (crash, kill, restart).
    let mut app = match App::connect_with_pid(Box::new(transport), "app", getpid(), 480, 320) {
        Ok(app) => app,
        Err(_) => exit(10),
    };
    main(&mut app);
    let code = app.run_loop();
    exit(code)
}

/// 60-Hz frame budget: sleep up to 16 ms (no-op on host).
pub fn pace() {
    let timespec = [0u64.to_le_bytes(), 16_000_000u64.to_le_bytes()];
    unsafe {
        syscall3(NR::nanosleep, timespec.as_ptr() as u64, 0, 0);
    }
}

/// Monotonic milliseconds (`CLOCK_MONOTONIC`); 0 if the syscall fails.
pub fn monotonic_ms() -> u64 {
    let mut ts = [0u8; 16];
    let ret = unsafe { syscall3(NR::clock_gettime, 1, ts.as_mut_ptr() as u64, 0) };
    if ret < 0 {
        return 0;
    }
    let sec = u64::from_le_bytes(ts[0..8].try_into().unwrap_or([0; 8]));
    let nsec = u64::from_le_bytes(ts[8..16].try_into().unwrap_or([0; 8]));
    sec.saturating_mul(1000).saturating_add(nsec / 1_000_000)
}

pub fn exit(code: i32) -> ! {
    unsafe {
        syscall3(NR::exit_group, code as u64, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}

pub fn trace(text: &str) {
    unsafe {
        syscall3(NR::write, 2, text.as_ptr() as u64, text.len() as u64);
    }
}

pub fn log_writer(text: &str) {
    unsafe {
        syscall3(NR::write, 2, text.as_ptr() as u64, text.len() as u64);
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    if let Some(location) = info.location() {
        rkos_log::logln!(
            "app panic: {}:{}: {}",
            location.file(),
            location.line(),
            info.message()
        );
    } else {
        rkos_log::logln!("app panic: {}", info.message());
    }
    exit(127)
}
