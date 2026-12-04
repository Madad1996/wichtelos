//! `std` thread/sync/TLS proof for rkos.
//!
//! Spawns two OS threads (`clone(CLONE_VM|CLONE_THREAD)`), lets both increment
//! a shared `Arc<Mutex<u32>>` 1000 times each, joins them and prints the
//! result. Along the way it exercises `thread_local!`, `Once`, `RwLock` and a
//! `Barrier` (Condvar) so a single run covers the whole Phase-C PAL:
//!
//! * `Arc<Mutex<_>>` – futex mutex + atomics across a shared address space,
//! * `thread_local!` – key-based TLS block per thread (TPIDR_EL0),
//! * `Once` – futex-based once + poisoning state machine,
//! * `Barrier` – Condvar wait/notify-all,
//! * `thread::yield_now`/`join` – sched_yield + join futex.

#![feature(rt)]
#![feature(restricted_std)]

use core::arch::asm;
use core::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Barrier, Mutex, Once, RwLock};
use std::thread;

/// 2 workers x 1000 increments.
const WORKERS: u32 = 2;
const INCREMENTS: u32 = 1000;

static INIT: Once = Once::new();
static INIT_RUNS: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// Per-thread counter: proves that each thread has its own TLS block.
    static LOCAL: Cell<u32> = const { Cell::new(0) };
}

fn main() {
    println!("std-thread-demo: start (workers={WORKERS}, increments={INCREMENTS})");

    let shared = Arc::new(Mutex::new(0u32));
    let readers = Arc::new(RwLock::new(0u32));
    // main + two workers meet once: every thread has its TLS block ready.
    let barrier = Arc::new(Barrier::new((WORKERS + 1) as usize));

    let mut handles = Vec::new();
    for id in 0..WORKERS {
        let shared = Arc::clone(&shared);
        let readers = Arc::clone(&readers);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            // Every thread runs the initializer exactly once *per process*.
            INIT.call_once(|| {
                INIT_RUNS.fetch_add(1, Ordering::SeqCst);
            });
            barrier.wait();
            println!("std-thread-demo: worker {id} running");

            for i in 0..INCREMENTS {
                LOCAL.with(|local| {
                    local.set(local.get() + 1);
                });
                *shared.lock().unwrap() += 1;
                // Exercise a reader lock while writers are active.
                let snapshot = *readers.read().unwrap();
                assert!(snapshot <= WORKERS * INCREMENTS);
                if i % 250 == 0 {
                    thread::yield_now();
                }
            }

            LOCAL.with(|local| {
                assert_eq!(local.get(), INCREMENTS, "thread-local counter drifted");
            });
            *readers.write().unwrap() += 1;
            println!("std-thread-demo: worker {id} done");
            id
        }));
    }

    // The main thread takes part in the barrier too.
    barrier.wait();
    println!("std-thread-demo: barrier released");

    let mut ids = Vec::new();
    for handle in handles {
        ids.push(handle.join().unwrap());
    }
    ids.sort_unstable();
    assert_eq!(ids, vec![0, 1]);

    let total = *shared.lock().unwrap();
    let reader_updates = *readers.read().unwrap();
    println!("std-thread-demo: total={total} reader_updates={reader_updates}");
    assert_eq!(total, WORKERS * INCREMENTS);
    assert_eq!(reader_updates, WORKERS);
    assert_eq!(INIT_RUNS.load(Ordering::SeqCst), 1, "Once ran more than once");
    println!("std-thread-demo: PASS");
}

/// EL0 entry point: hand `argc`/`argv` from the Linux-style initial stack to
/// std's runtime (same shape as `std-hello`/`std-probe`).
#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    let sp: usize;
    unsafe {
        asm!("mov {}, sp", out(reg) sp, options(nomem, nostack));
    }
    let argc = unsafe { *(sp as *const isize) };
    let argv = (sp + core::mem::size_of::<usize>()) as *const *const u8;
    let code = std::rt::lang_start::<()>(main, argc, argv, 0);
    std::process::exit(code as i32)
}
