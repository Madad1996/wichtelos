//! Event-loop syscalls: `ppoll`/`pselect6` readiness and timeouts.

mod common;

use common::*;
use rkos_linux_abi::poll::{POLLIN, POLLNVAL, POLLOUT};
use rkos_linux_abi::{Errno, FileTable, NR};

fn pollfd(fd: i32, events: i16) -> [u8; 8] {
    let mut raw = [0u8; 8];
    raw[..4].copy_from_slice(&fd.to_le_bytes());
    raw[4..6].copy_from_slice(&events.to_le_bytes());
    raw
}

fn socket_pair(h: &mut Harness) -> (i32, i32) {
    let sv = h.user_buf(8);
    assert_eq!(h.call(NR::socketpair, [1, 5, 0, sv, 0, 0]), Ok(0));
    let raw = h.get(sv, 8);
    (read_u32(&raw, 0) as i32, read_u32(&raw, 4) as i32)
}

#[test]
fn ppoll_reports_a_readable_socket() {
    let mut h = Harness::new();
    let (a, b) = socket_pair(&mut h);
    assert_eq!(h.files.sendmsg(b, b"hi", &[], 0), Ok(2));

    let fds = h.user_buf(8);
    h.put(fds, &pollfd(a, POLLIN as i16));
    let timeout = h.user_buf(16);
    h.put(timeout, &timespec(0, 0));

    assert_eq!(h.call(NR::ppoll, [fds, 1, timeout, 0, 0, 0]), Ok(1));
    let raw = h.get(fds, 8);
    assert_eq!(read_u16(&raw, 6), POLLIN);
}

#[test]
fn ppoll_sets_pollnval_for_a_bad_fd() {
    let mut h = Harness::new();
    let fds = h.user_buf(8);
    h.put(fds, &pollfd(99, POLLIN as i16));
    let timeout = h.user_buf(16);
    h.put(timeout, &timespec(0, 0));

    assert_eq!(h.call(NR::ppoll, [fds, 1, timeout, 0, 0, 0]), Ok(1));
    assert_eq!(read_u16(&h.get(fds, 8), 6), POLLNVAL);
}

#[test]
fn ppoll_honours_the_timeout() {
    let mut h = Harness::new();
    let (a, _b) = socket_pair(&mut h);
    let fds = h.user_buf(8);
    h.put(fds, &pollfd(a, POLLIN as i16));
    let timeout = h.user_buf(16);
    h.put(timeout, &timespec(0, 10_000_000)); // 10 ms

    assert_eq!(h.call(NR::ppoll, [fds, 1, timeout, 0, 0, 0]), Ok(0));
    assert_eq!(h.proc.sleeps, vec![10]);
    // A socket is always writable.
    h.put(fds, &pollfd(a, POLLOUT as i16));
    assert_eq!(h.call(NR::ppoll, [fds, 1, timeout, 0, 0, 0]), Ok(1));
    assert_eq!(read_u16(&h.get(fds, 8), 6), POLLOUT);
}

#[test]
fn ppoll_validates_nfds_and_pointer() {
    let mut h = Harness::new();
    assert_eq!(h.call(NR::ppoll, [0, 65, 0, 0, 0, 0]), Err(Errno::Inval));
    assert_eq!(h.call(NR::ppoll, [0, 1, 0, 0, 0, 0]), Err(Errno::Fault));
    assert_eq!(
        h.call(NR::ppoll, [u64::MAX, 1, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
}

#[test]
fn pselect6_reports_the_read_set() {
    let mut h = Harness::new();
    let (a, b) = socket_pair(&mut h);
    assert_eq!(h.files.sendmsg(b, b"x", &[], 0), Ok(1));

    let nfds = (a + 1) as u64;
    let set = h.user_buf(8);
    let mut bits = [0u8; 8];
    bits[(a as usize) / 8] = 1 << ((a as usize) % 8);
    h.put(set, &bits);
    let timeout = h.user_buf(16);
    h.put(timeout, &timespec(0, 0));

    assert_eq!(h.call(NR::pselect6, [nfds, set, 0, 0, timeout, 0]), Ok(1));
    let returned = h.get(set, 8);
    assert_ne!(returned[(a as usize) / 8] & (1 << ((a as usize) % 8)), 0);

    // Nothing writable in the read set -> cleared.
    h.put(set, &bits);
    assert_eq!(
        h.call(NR::pselect6, [nfds, 0, set, 0, timeout, 0]),
        Ok(1),
        "the socket is writable"
    );

    assert_eq!(
        h.call(NR::pselect6, [1025, 0, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
    assert_eq!(
        h.call(NR::pselect6, [8, u64::MAX, 0, 0, timeout, 0]),
        Err(Errno::Fault)
    );
}

#[test]
fn pselect6_timeout_without_ready_fds() {
    let mut h = Harness::new();
    let (a, _b) = socket_pair(&mut h);
    let nfds = (a + 1) as u64;
    let set = h.user_buf(8);
    let mut bits = [0u8; 8];
    bits[(a as usize) / 8] = 1 << ((a as usize) % 8);
    h.put(set, &bits);
    let timeout = h.user_buf(16);
    h.put(timeout, &timespec(0, 5_000_000));

    assert_eq!(h.call(NR::pselect6, [nfds, set, 0, 0, timeout, 0]), Ok(0));
    assert_eq!(h.proc.sleeps, vec![5]);
    assert_eq!(h.get(set, 8), [0u8; 8]);
}
