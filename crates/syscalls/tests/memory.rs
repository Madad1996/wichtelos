//! Memory syscalls: `brk`, `mmap`, `munmap`, `mprotect`, `mremap` and the
//! locked/advice no-ops.

mod common;

use common::*;
use rkos_linux_abi::{Errno, NR};
use rkos_syscalls::mem::{
    MAP_ANONYMOUS, MAP_FIXED, MAP_PRIVATE, MREMAP_FIXED, MREMAP_MAYMOVE, PROT_READ, PROT_WRITE,
};
use rkos_syscalls::{HEAP_BASE, HEAP_END, USER_MMAP_BASE, USER_MMAP_END};

const RW: u64 = PROT_READ | PROT_WRITE;
const ANON: u64 = MAP_PRIVATE | MAP_ANONYMOUS;

fn mmap_anon(h: &mut Harness, addr: u64, len: u64, extra_flags: u64) -> u64 {
    h.call(NR::mmap, [addr, len, RW, ANON | extra_flags, 0, 0])
        .expect("mmap failed")
}

#[test]
fn brk_reports_and_moves_the_break() {
    let mut h = Harness::new();
    assert_eq!(h.brk, HEAP_BASE);

    assert_eq!(h.call0(NR::brk), Ok(HEAP_BASE));

    let grown = HEAP_BASE + 0x2000;
    assert_eq!(h.call(NR::brk, [grown, 0, 0, 0, 0, 0]), Ok(grown));
    assert_eq!(h.brk, grown);
    assert_eq!(h.call0(NR::brk), Ok(grown));

    let shrunk = HEAP_BASE + 0x1000;
    assert_eq!(h.call(NR::brk, [shrunk, 0, 0, 0, 0, 0]), Ok(shrunk));
    assert_eq!(h.brk, shrunk);

    assert_eq!(h.call(NR::brk, [HEAP_BASE, 0, 0, 0, 0, 0]), Ok(HEAP_BASE));
    assert_eq!(h.brk, HEAP_BASE);
}

#[test]
fn brk_rejects_addresses_outside_the_heap_window() {
    let mut h = Harness::new();

    assert_eq!(
        h.call(NR::brk, [HEAP_BASE - 1, 0, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert_eq!(
        h.call(NR::brk, [HEAP_END + 1, 0, 0, 0, 0, 0]),
        Err(Errno::NoMem)
    );
    assert_eq!(
        h.call(NR::brk, [u64::MAX, 0, 0, 0, 0, 0]),
        Err(Errno::NoMem)
    );
    assert_eq!(h.brk, HEAP_BASE, "failed brk must not move the break");
}

#[test]
fn brk_survives_a_garbage_initial_break() {
    let mut h = Harness::new();
    h.brk = 0x1234;
    assert_eq!(h.call0(NR::brk), Ok(HEAP_BASE));

    h.brk = u64::MAX;
    let target = HEAP_BASE + 0x400;
    assert_eq!(h.call(NR::brk, [target, 0, 0, 0, 0, 0]), Ok(target));
    assert_eq!(h.brk, target);
}

#[test]
fn mmap_bumps_the_hint_and_is_page_aligned() {
    let mut h = Harness::new();
    assert_eq!(h.mmap_hint, USER_MMAP_BASE);

    let first = h
        .call(NR::mmap, [0, 5000, RW, ANON, 0, 0])
        .expect("anonymous mmap failed");
    assert_eq!(first, USER_MMAP_BASE);
    assert_eq!(first % 4096, 0);
    assert_eq!(h.mmap_hint, USER_MMAP_BASE + 8192);

    let second = h
        .call(NR::mmap, [0xDEAD_0000, 4096, RW, ANON, 0, 0])
        .expect("second mmap failed");
    assert_eq!(second, USER_MMAP_BASE + 8192);
    assert_eq!(h.mmap_hint, USER_MMAP_BASE + 12 * 1024);
}

#[test]
fn mmap_reports_exact_errors() {
    let mut h = Harness::new();

    assert_eq!(h.call(NR::mmap, [0, 0, RW, ANON, 0, 0]), Err(Errno::Inval));
    // File-backed mapping without an mmap-able descriptor.
    let plain = h.files.add_file(b"data");
    assert_eq!(
        h.call(NR::mmap, [0, 4096, RW, MAP_PRIVATE, plain as u64, 0]),
        Err(Errno::NotSupp)
    );
    assert_eq!(
        h.call(NR::mmap, [0, 4096, RW, MAP_PRIVATE, 99, 0]),
        Err(Errno::BadF)
    );
    assert_eq!(
        h.call(NR::mmap, [0, u64::MAX, RW, ANON, 0, 0]),
        Err(Errno::NoMem)
    );
    assert_eq!(h.mmap_hint, USER_MMAP_BASE);
}

#[test]
fn mmap_fixed_checks_alignment_and_window() {
    let mut h = Harness::new();
    let fixed = USER_MMAP_BASE + 0x10_0000;

    assert_eq!(
        h.call(NR::mmap, [fixed, 4096, RW, ANON | MAP_FIXED, 0, 0]),
        Ok(fixed)
    );
    assert!(h.mmap_hint >= fixed + 4096);

    // Not page aligned.
    assert_eq!(
        h.call(NR::mmap, [fixed + 1, 4096, RW, ANON | MAP_FIXED, 0, 0]),
        Err(Errno::Inval)
    );
    // Below the mmap window.
    assert_eq!(
        h.call(NR::mmap, [0x1000_0000, 4096, RW, ANON | MAP_FIXED, 0, 0]),
        Err(Errno::Fault)
    );
    // Runs past the end of the window.
    assert_eq!(
        h.call(
            NR::mmap,
            [USER_MMAP_END - 4096, 8192, RW, ANON | MAP_FIXED, 0, 0]
        ),
        Err(Errno::NoMem)
    );
}

#[test]
fn munmap_unmaps_and_validates() {
    let mut h = Harness::new();
    let mapping = mmap_anon(&mut h, 0, 3 * 4096, 0);
    assert_eq!(mapping, USER_MMAP_BASE);
    assert_eq!(h.mmap_hint, USER_MMAP_BASE + 3 * 4096);

    // Hole in the middle: accepted, hint unchanged.
    assert_eq!(h.call(NR::munmap, [mapping, 8192, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.mmap_hint, USER_MMAP_BASE + 3 * 4096);

    // Topmost mapping: shrinks the bump pointer.
    assert_eq!(
        h.call(NR::munmap, [mapping + 8192, 4096, 0, 0, 0, 0]),
        Ok(0)
    );
    assert_eq!(h.mmap_hint, mapping + 8192);

    // Errors.
    assert_eq!(
        h.call(NR::munmap, [mapping + 1, 4096, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::munmap, [mapping, 0, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::munmap, [USER_MMAP_BASE + 0x100_0000, 4096, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert_eq!(
        h.call(NR::munmap, [0x4000_0000, 4096, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
}

#[test]
fn mprotect_accepts_heap_and_mmap_ranges_only() {
    let mut h = Harness::new();
    h.call(NR::brk, [HEAP_BASE + 0x2000, 0, 0, 0, 0, 0])
        .unwrap();
    let mapping = mmap_anon(&mut h, 0, 4096, 0);

    assert_eq!(h.call(NR::mprotect, [HEAP_BASE, 4096, RW, 0, 0, 0]), Ok(0));
    assert_eq!(h.call(NR::mprotect, [mapping, 4096, RW, 0, 0, 0]), Ok(0));
    // Zero length succeeds.
    assert_eq!(h.call(NR::mprotect, [HEAP_BASE, 0, 0, 0, 0, 0]), Ok(0));
    // Beyond the break.
    assert_eq!(
        h.call(NR::mprotect, [HEAP_BASE + 0x2000, 4096, RW, 0, 0, 0]),
        Err(Errno::Fault)
    );
    // Not page aligned.
    assert_eq!(
        h.call(NR::mprotect, [HEAP_BASE + 1, 4096, RW, 0, 0, 0]),
        Err(Errno::Inval)
    );
    // Nowhere near user memory.
    assert_eq!(
        h.call(NR::mprotect, [0x1000_0000, 4096, RW, 0, 0, 0]),
        Err(Errno::Fault)
    );
}

#[test]
fn mremap_grows_in_place_and_shrinks() {
    let mut h = Harness::new();
    let mapping = mmap_anon(&mut h, 0, 4096, 0);
    h.put(mapping, b"rkos");

    // The mapping ends at the bump pointer, so it can grow in place.
    let grown = h
        .call(NR::mremap, [mapping, 4096, 8192, 0, 0, 0])
        .expect("in-place mremap failed");
    assert_eq!(grown, mapping);
    assert_eq!(h.mmap_hint, mapping + 8192);
    assert_eq!(h.get(mapping, 4), b"rkos");

    let shrunk = h
        .call(NR::mremap, [mapping, 8192, 4096, 0, 0, 0])
        .expect("shrinking mremap failed");
    assert_eq!(shrunk, mapping);

    assert_eq!(
        h.call(NR::mremap, [mapping, 4096, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::mremap, [mapping + 1, 4096, 4096, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::mremap, [0x4000_0000, 4096, 4096, 0, 0, 0]),
        Err(Errno::Fault)
    );
    // MREMAP_FIXED without MREMAP_MAYMOVE.
    assert_eq!(
        h.call(NR::mremap, [mapping, 4096, 4096, MREMAP_FIXED, 0, 0]),
        Err(Errno::Inval)
    );
}

#[test]
fn mremap_moves_with_maymove_and_copies_bytes() {
    let mut h = Harness::new();
    let first = mmap_anon(&mut h, 0, 4096, 0);
    let second = mmap_anon(&mut h, 0, 4096, 0);
    h.put(first, b"rkos");

    let moved = h
        .call(NR::mremap, [first, 4096, 8192, MREMAP_MAYMOVE, 0, 0])
        .expect("moving mremap failed");
    assert_eq!(moved, second + 4096);
    assert_ne!(moved, first);
    assert_eq!(h.get(moved, 4), b"rkos");
    assert_eq!(h.mmap_hint, moved + 8192);
}

#[test]
fn mremap_fixed_moves_to_the_requested_address() {
    let mut h = Harness::new();
    let source = mmap_anon(&mut h, 0, 4096, 0);
    h.put(source, b"data");
    let target = USER_MMAP_BASE + 0x8000;

    let moved = h
        .call(
            NR::mremap,
            [source, 4096, 4096, MREMAP_MAYMOVE | MREMAP_FIXED, target, 0],
        )
        .expect("fixed mremap failed");
    assert_eq!(moved, target);
    assert_eq!(h.get(target, 4), b"data");
    assert!(h.mmap_hint >= target + 4096);
}

#[test]
fn memory_advice_and_locking_syscalls_are_noops() {
    let mut h = Harness::new();
    for nr in [
        NR::madvise,
        NR::msync,
        NR::mlock,
        NR::munlock,
        NR::mlockall,
        NR::munlockall,
    ] {
        assert_eq!(h.call(nr, [u64::MAX; 6]), Ok(0));
    }
}
