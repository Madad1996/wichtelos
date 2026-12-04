//! Kernel acceptance test for threads + futex (runs as `/apps/terminal.elf`
//! in a test package, so the DE spawns it as a real child process).
//!
//! Checks:
//! * `FUTEX_WAIT` with a 50 ms timeout on an unchanged word returns `ETIMEDOUT`
//!   (`-110`), i.e. the kernel parks and wakes by deadline,
//! * two threads (`clone(CLONE_VM|CLONE_THREAD|CLONE_SETTLS|
//!   CLONE_CHILD_CLEARTID)`) share the address space and increment a counter
//!   under a futex mutex,
//! * `CLONE_PARENT_SETTID` writes the TID, `CLONE_CHILD_CLEARTID` clears it on
//!   thread exit and the `FUTEX_WAKE` on it wakes the joiner.
//!
//! Built like `proc-fork.rs`:
//! `rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
//!        -C strip=symbols -C linker=aarch64-linux-gnu-gcc`.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const SYS_FUTEX: usize = 98;
const SYS_WRITE: usize = 64;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;

const CLONE_VM: u64 = 0x0000_0100;
const CLONE_FS: u64 = 0x0000_0200;
const CLONE_FILES: u64 = 0x0000_0400;
const CLONE_SIGHAND: u64 = 0x0000_0800;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_SYSVSEM: u64 = 0x0004_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;

const THREAD_FLAGS: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_THREAD
    | CLONE_SYSVSEM
    | CLONE_SETTLS
    | CLONE_PARENT_SETTID
    | CLONE_CHILD_CLEARTID;

const THREADS: usize = 2;
const ITERATIONS: u64 = 500;
const STACK_SIZE: usize = 64 * 1024;

#[repr(align(16))]
struct AlignedStack([u8; STACK_SIZE]);
#[repr(align(16))]
struct AlignedTls([u8; 64]);

static mut STACKS: [AlignedStack; THREADS] =
    [const { AlignedStack([0; STACK_SIZE]) }; THREADS];
static mut TLS_BLOCKS: [AlignedTls; THREADS] = [const { AlignedTls([0; 64]) }; THREADS];

/// Futex mutex and shared state (shared through `CLONE_VM`).
static LOCK: AtomicU32 = AtomicU32::new(0);
static COUNTER: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU32 = AtomicU32::new(0);
static TID: [AtomicU32; THREADS] = [AtomicU32::new(1), AtomicU32::new(1)];
static PARENT_TID: [AtomicU32; THREADS] = [AtomicU32::new(0), AtomicU32::new(0)];
/// Word for the timeout test (never changed, never woken).
static TIMEOUT_WORD: AtomicU32 = AtomicU32::new(0);

core::arch::global_asm!(
    r#"
.section .text.rkos_thread_clone, "ax"
.global rkos_thread_clone
.type rkos_thread_clone, %function
// x0=flags x1=stack x2=ptid x3=tls x4=ctid x5=entry x6=arg
rkos_thread_clone:
    stp x29, x30, [sp, #-16]!
    mov x19, x5                 // entry
    mov x20, x6                 // arg
    mov x8, #220                // clone
    svc #0
    cbnz x0, 2f                 // parent: x0 = tid
    // child: x0 == 0, SP is the new stack
    mov x0, x20
    blr x19
    mov x0, #0
    mov x8, #93                 // exit
    svc #0
2:
    ldp x29, x30, [sp], #16
    ret
.size rkos_thread_clone, .-rkos_thread_clone
"#
);

extern "C" {
    fn rkos_thread_clone(
        flags: u64,
        stack: u64,
        parent_tid: u64,
        tls: u64,
        child_tid: u64,
        entry: u64,
        arg: u64,
    ) -> i64;
}

fn write_num(mut value: i64) {
    let mut buffer = [0u8; 24];
    let mut index = buffer.len();
    let negative = value < 0;
    if negative {
        value = -value;
    }
    loop {
        index -= 1;
        buffer[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    if negative {
        index -= 1;
        buffer[index] = b'-';
    }
    if let Ok(text) = core::str::from_utf8(&buffer[index..]) {
        write_out(text);
    }
}

fn write_out(text: &str) {
    let mut rest = text.as_bytes();
    while !rest.is_empty() {
        let result = syscall4(
            SYS_WRITE,
            1,
            rest.as_ptr() as u64,
            rest.len() as u64,
            0,
        );
        if result <= 0 {
            return;
        }
        rest = &rest[result as usize..];
    }
}

fn syscall4(number: usize, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let result: i64;
    // SAFETY: Linux/AArch64 syscall ABI.
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") number,
            inlateout("x0") a0 => result,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            options(nostack)
        );
    }
    result
}

fn futex_wait(addr: u64, expected: u32, timeout_ms: Option<u64>) -> i64 {
    let mut timespec = [0u8; 16];
    let pointer = match timeout_ms {
        Some(ms) => {
            timespec[0..8].copy_from_slice(&(ms / 1000).to_le_bytes());
            timespec[8..16].copy_from_slice(&((ms % 1000) * 1_000_000).to_le_bytes());
            timespec.as_ptr() as u64
        }
        None => 0,
    };
    syscall4(SYS_FUTEX, addr, FUTEX_WAIT, u64::from(expected), pointer)
}

fn futex_wake(addr: u64, count: u32) -> i64 {
    syscall4(SYS_FUTEX, addr, FUTEX_WAKE, u64::from(count), 0)
}

fn lock() {
    loop {
        if LOCK
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return;
        }
        // The kernel compares the word before parking, so the store+wake in
        // `unlock` cannot be lost.
        futex_wait(&LOCK as *const AtomicU32 as u64, 1, None);
    }
}

fn unlock() {
    LOCK.store(0, Ordering::SeqCst);
    futex_wake(&LOCK as *const AtomicU32 as u64, 1);
}

extern "C" fn worker(_arg: u64) {
    for _ in 0..ITERATIONS {
        lock();
        COUNTER.fetch_add(1, Ordering::SeqCst);
        unlock();
    }
    let finished = DONE.fetch_add(1, Ordering::SeqCst) + 1;
    futex_wake(&DONE as *const AtomicU32 as u64, 16);
    let _ = finished;
}

fn spawn(index: usize) -> i64 {
    let stack_top = unsafe { STACKS[index].0.as_ptr() as u64 + STACK_SIZE as u64 };
    let tls = unsafe { TLS_BLOCKS[index].0.as_ptr() as u64 };
    let child_tid = &TID[index] as *const AtomicU32 as u64;
    let parent_tid = &PARENT_TID[index] as *const AtomicU32 as u64;
    // SAFETY: the trampoline switches to the provided stack for the child.
    unsafe {
        rkos_thread_clone(
            THREAD_FLAGS,
            stack_top,
            parent_tid,
            tls,
            child_tid,
            worker as *const () as usize as u64,
            0,
        )
    }
}

fn join(index: usize) {
    loop {
        let tid = TID[index].load(Ordering::SeqCst);
        if tid == 0 {
            return;
        }
        futex_wait(
            &TID[index] as *const AtomicU32 as u64,
            tid,
            Some(2000),
        );
    }
}

fn main() {
    write_out("THREAD-TEST: start\n");

    // 1) FUTEX_WAIT timeout on an unchanged word.
    let timeout = futex_wait(
        &TIMEOUT_WORD as *const AtomicU32 as u64,
        0,
        Some(50),
    );
    write_out("THREAD-TEST: futex timeout -> "); write_num(timeout); write_out(" (expected -110)\n");

    // 2) Two threads, shared counter under a futex mutex.
    let mut tids = [0i64; THREADS];
    for index in 0..THREADS {
        tids[index] = spawn(index);
        let reported = PARENT_TID[index].load(Ordering::SeqCst);
        write_out("THREAD-TEST: clone thread "); write_num(index as i64);
        write_out(" -> tid "); write_num(tids[index]);
        write_out(" (parent_settid "); write_num(reported as i64); write_out(")\n");
    }

    // 3) Join: wait until CLONE_CHILD_CLEARTID zeroed the tid word.
    for index in 0..THREADS {
        join(index);
        write_out("THREAD-TEST: joined thread "); write_num(index as i64);
        write_out(" (ctid cleared)\n");
    }

    let counter = COUNTER.load(Ordering::SeqCst);
    let expected = ITERATIONS * THREADS as u64;
    write_out("THREAD-TEST: counter = "); write_num(counter as i64);
    write_out(" (expected "); write_num(expected as i64); write_out(") ");
    write_out(if counter == expected { "OK\n" } else { "FAIL\n" });
    let done = DONE.load(Ordering::SeqCst);
    write_out("THREAD-TEST: done = "); write_num(done as i64);
    write_out(" (expected "); write_num(THREADS as i64); write_out(")\n");
    write_out("THREAD-TEST: end\n");
    if counter != expected || done != THREADS as u32 {
        std::process::exit(1);
    }
}
