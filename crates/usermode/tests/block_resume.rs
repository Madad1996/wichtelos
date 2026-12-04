//! The scheduler must not retry a syscall that only yielded its quantum.
//!
//! A file `read` that returns the last block and then reaches the cooperative
//! syscall quantum leaves EL0 with `blocked = true`, but the read already
//! completed and the handler stored `x0 = 1024`. Rewinding the PC here would
//! re-execute the read at the already advanced file offset: the retry sees EOF
//! (or the next block) and the block read first is silently dropped. This is
//! the live "last block missing" signature (`wc -c` = size - 1024).

use rkos_usermode::blocked_resume_pc;

#[test]
fn quantum_yield_after_read_is_not_retried() {
    // PC after the `svc`; the read returned its bytes.
    assert_eq!(blocked_resume_pc(0x400e1c, true), None);
}

#[test]
fn real_blocking_syscall_is_retried_at_the_svc() {
    assert_eq!(blocked_resume_pc(0x400e1c, false), Some(0x400e18));
}
