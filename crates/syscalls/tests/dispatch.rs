//! Dispatcher-level tests: unknown numbers, table integrity and "no panic on
//! absurd arguments".

mod common;

use std::panic::{catch_unwind, AssertUnwindSafe};

use common::*;
use rkos_linux_abi::{Errno, NR};
use rkos_syscalls::dispatch::{name_of, TABLE};
use rkos_syscalls::HEAP_BASE;

#[test]
fn unknown_syscall_numbers_return_enosys() {
    let mut h = Harness::new();
    let unknown = [
        1u64, // io_destroy
        5,    // setxattr
        999,
        u64::MAX,
        NR::io_setup,
        NR::mount,
        NR::syslog,
        NR::statx,
        123_456,
    ];
    for nr in unknown {
        assert_eq!(h.call(nr, [0; 6]), Err(Errno::NoSys), "nr {nr}");
    }
    // An unknown syscall must not touch any state.
    assert!(h.console.out.is_empty());
    assert_eq!(h.brk, HEAP_BASE);
}

#[test]
fn table_has_unique_numbers() {
    for (index, entry) in TABLE.iter().enumerate() {
        for other in &TABLE[index + 1..] {
            assert_ne!(
                entry.nr, other.nr,
                "duplicate syscall number {} ({} vs {})",
                entry.nr, entry.name, other.name
            );
        }
    }
}

#[test]
fn name_lookup_works() {
    assert_eq!(name_of(NR::write), Some("write"));
    assert_eq!(name_of(NR::mmap), Some("mmap"));
    assert_eq!(name_of(NR::uname), Some("uname"));
    assert_eq!(name_of(123_456), None);
}

#[test]
fn every_table_entry_is_dispatched() {
    let mut h = Harness::new();
    for entry in TABLE {
        // These two never return (they call `proc.exit`).
        if matches!(entry.nr, NR::exit | NR::exit_group) {
            continue;
        }
        let result = h.call(entry.nr, [0; 6]);
        assert_ne!(
            result,
            Err(Errno::NoSys),
            "{} ({}) is in the table but returns NoSys",
            entry.name,
            entry.nr
        );
    }
}

#[test]
fn absurd_arguments_never_panic() {
    let mut h = Harness::new();
    for entry in TABLE {
        // `exit`/`exit_group` panic in the mock by design.
        if matches!(entry.nr, NR::exit | NR::exit_group) {
            continue;
        }
        let result = catch_unwind(AssertUnwindSafe(|| h.call(entry.nr, [u64::MAX; 6])));
        assert!(
            result.is_ok(),
            "{} ({}) panicked on u64::MAX arguments",
            entry.name,
            entry.nr
        );
    }
}

#[test]
fn dispatcher_errors_are_stable_across_repeated_calls() {
    let mut h = Harness::new();
    for _ in 0..10 {
        assert_eq!(h.call(9_999, [0; 6]), Err(Errno::NoSys));
    }
}
