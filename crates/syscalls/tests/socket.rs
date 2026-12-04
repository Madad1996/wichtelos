//! AF_UNIX sockets + `SCM_RIGHTS` fd passing (Mini-Surface transport).

mod common;

use common::*;
use rkos_linux_abi::{Errno, NR};

fn socket_pair(h: &mut Harness) -> (i32, i32) {
    let sv = h.user_buf(8);
    assert_eq!(h.call(NR::socketpair, [1, 5, 0, sv, 0, 0]), Ok(0));
    let raw = h.get(sv, 8);
    (read_u32(&raw, 0) as i32, read_u32(&raw, 4) as i32)
}

#[test]
fn sendmsg_recvmsg_pass_an_fd_via_scm_rights() {
    let mut h = Harness::new();
    let (a, b) = socket_pair(&mut h);
    let payload = h.put_str("hello");
    let carried = h.files.add_file(b"shared-buffer");

    let control = h.user_buf(32);
    h.put(control, &cmsg_rights(&[carried]));
    let iov = h.user_buf(16);
    h.put(iov, &iovec(payload, 5));
    let msg = h.user_buf(56);
    h.put(msg, &msghdr(iov, 1, control, 20));

    assert_eq!(h.call(NR::sendmsg, [b as u64, msg, 0, 0, 0, 0]), Ok(5));
    assert_eq!(h.files.last_sent_fds, vec![carried]);

    let out = h.user_buf(16);
    let control_out = h.user_buf(64);
    let iov_out = h.user_buf(16);
    h.put(iov_out, &iovec(out, 16));
    let msg_out = h.user_buf(56);
    h.put(msg_out, &msghdr(iov_out, 1, control_out, 64));

    assert_eq!(h.call(NR::recvmsg, [a as u64, msg_out, 0, 0, 0, 0]), Ok(5));
    assert_eq!(h.get(out, 5), b"hello");

    let cmsg = h.get(control_out, 20);
    assert_eq!(read_u64(&cmsg, 0), 20, "cmsg_len");
    assert_eq!(read_u32(&cmsg, 8), 1, "SOL_SOCKET");
    assert_eq!(read_u32(&cmsg, 12), 1, "SCM_RIGHTS");
    let received_fd = read_u32(&cmsg, 16) as i32;
    assert!(received_fd >= 3);
    assert_eq!(h.files.file(received_fd).data, b"shared-buffer");

    let header = h.get(msg_out, 56);
    assert_eq!(read_u64(&header, 40), 20, "msg_controllen");
}

#[test]
fn recvmsg_without_control_buffer_sets_msg_ctrunc() {
    let mut h = Harness::new();
    let (a, b) = socket_pair(&mut h);
    let carried = h.files.add_file(b"shared");
    let payload = h.put_str("x");
    let control = h.user_buf(32);
    h.put(control, &cmsg_rights(&[carried]));
    let iov = h.user_buf(16);
    h.put(iov, &iovec(payload, 1));
    let msg = h.user_buf(56);
    h.put(msg, &msghdr(iov, 1, control, 20));
    assert_eq!(h.call(NR::sendmsg, [b as u64, msg, 0, 0, 0, 0]), Ok(1));

    let out = h.user_buf(8);
    let iov_out = h.user_buf(16);
    h.put(iov_out, &iovec(out, 8));
    let msg_out = h.user_buf(56);
    h.put(msg_out, &msghdr(iov_out, 1, 0, 0));
    assert_eq!(h.call(NR::recvmsg, [a as u64, msg_out, 0, 0, 0, 0]), Ok(1));
    let header = h.get(msg_out, 56);
    assert_ne!(read_u32(&header, 48) & 0x8, 0, "MSG_CTRUNC");
}

#[test]
fn bind_listen_connect_accept_roundtrip() {
    let mut h = Harness::new();
    let listener = h.call(NR::socket, [1, 5, 0, 0, 0, 0]).unwrap() as i32;
    let address = h.user_buf(110);
    h.put(address, &sockaddr_un("/run/de.sock"));
    assert_eq!(
        h.call(NR::bind, [listener as u64, address, 110, 0, 0, 0]),
        Ok(0)
    );
    assert_eq!(h.call(NR::listen, [listener as u64, 8, 0, 0, 0, 0]), Ok(0));

    let client = h.call(NR::socket, [1, 5, 0, 0, 0, 0]).unwrap() as i32;
    assert_eq!(
        h.call(NR::connect, [client as u64, address, 110, 0, 0, 0]),
        Ok(0)
    );

    let addr_out = h.user_buf(110);
    let addrlen_out = h.user_buf(4);
    h.put(addrlen_out, &110u32.to_le_bytes());
    let server = h
        .call(
            NR::accept,
            [listener as u64, addr_out, addrlen_out, 0, 0, 0],
        )
        .expect("accept failed");
    assert!(server >= 3);
    assert_eq!(read_u32(&h.get(addrlen_out, 4), 0), 110);
}

#[test]
fn socket_errors_are_reported() {
    let mut h = Harness::new();
    let (a, _b) = socket_pair(&mut h);

    // recvmsg on an empty socket.
    let out = h.user_buf(8);
    let iov = h.user_buf(16);
    h.put(iov, &iovec(out, 8));
    let msg = h.user_buf(56);
    h.put(msg, &msghdr(iov, 1, 0, 0));
    assert_eq!(
        h.call(NR::recvmsg, [a as u64, msg, 0, 0, 0, 0]),
        Err(Errno::Again)
    );

    // Bad fds.
    assert_eq!(h.call(NR::sendmsg, [99, msg, 0, 0, 0, 0]), Err(Errno::BadF));
    assert_eq!(h.call(NR::recvmsg, [99, msg, 0, 0, 0, 0]), Err(Errno::BadF));
    // Wrong address family.
    let address = h.user_buf(110);
    let mut raw = sockaddr_un("/x");
    raw[..2].copy_from_slice(&2u16.to_le_bytes()); // AF_INET
    h.put(address, &raw);
    assert_eq!(
        h.call(NR::bind, [a as u64, address, 110, 0, 0, 0]),
        Err(Errno::Inval)
    );
    // Unknown path.
    let unknown = h.user_buf(110);
    h.put(unknown, &sockaddr_un("/run/does-not-exist"));
    assert_eq!(
        h.call(NR::connect, [a as u64, unknown, 110, 0, 0, 0]),
        Err(Errno::NoEnt)
    );
}
