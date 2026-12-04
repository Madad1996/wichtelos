//! Host tests against smoltcp's `Loopback` medium: no hardware at all.
//!
//! The loopback device echoes every transmitted frame back into the interface,
//! so the stack talks to its own 10.0.2.15 address. This exercises the ICMP
//! auto-reply, TCP handshake/data/close and UDP round-trip paths, plus the
//! millisecond time accounting.

use rkos_net::{Network, TcpState};
use smoltcp::phy::{Loopback, Medium};
use smoltcp::wire::{IpAddress, Ipv4Address};

const MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];
const LOOPBACK_IP: Ipv4Address = Ipv4Address::new(10, 0, 2, 15);

fn loopback() -> Network<Loopback> {
    Network::over(Loopback::new(Medium::Ethernet), MAC).expect("valid MAC")
}

#[test]
fn starts_with_qemu_address() {
    let net = loopback();
    assert_eq!(net.ip(), Some(LOOPBACK_IP));
    assert_eq!(net.gateway(), Some(Ipv4Address::new(10, 0, 2, 2)));
    assert!(!net.dhcp_enabled());
}

#[test]
fn set_static_replaces_address() {
    let mut net = loopback();
    net.set_static(Ipv4Address::new(192, 168, 7, 2), 24, Ipv4Address::new(192, 168, 7, 1));
    assert_eq!(net.ip(), Some(Ipv4Address::new(192, 168, 7, 2)));
    assert_eq!(net.gateway(), Some(Ipv4Address::new(192, 168, 7, 1)));
}

#[test]
fn icmp_echo_reply_loopback() {
    let mut net = loopback();
    net.poll(100);
    let request = net.ping(LOOPBACK_IP).expect("ping socket");

    let mut reply = None;
    for now in 101..400 {
        net.poll(now);
        if let Some(result) = net.ping_result(request) {
            reply = Some(result);
            break;
        }
    }
    let reply = reply.expect("loopback ICMP echo reply");
    assert_eq!(reply.target, LOOPBACK_IP);
    assert_eq!(reply.seq_no, 0);
    // Two poll rounds (request -> auto reply, reply -> socket) at ~1 ms.
    assert!(reply.rtt_ms < 50, "unexpected RTT {}", reply.rtt_ms);
}

#[test]
fn tcp_echo_and_clean_close_loopback() {
    let mut net = loopback();
    net.poll(0);
    let own = net.ip().expect("ip");
    let mut listener = net.tcp_listen(5555).expect("listen");
    let client = net.tcp_connect(own, 5555).expect("connect");

    let mut server = None;
    for now in 1..500 {
        net.poll(now);
        if server.is_none() {
            server = net.tcp_accept(&mut listener);
        }
        if let Some(server) = server {
            if net.tcp_connected(client) && net.tcp_connected(server) {
                break;
            }
        }
        assert!(now < 499, "TCP handshake did not complete");
    }
    let server = server.expect("accepted connection");
    assert!(net.tcp_connected(client));

    // Client -> server.
    assert_eq!(net.tcp_write(client, b"hello").expect("write"), 5);
    let mut buffer = [0u8; 8];
    let mut received = 0;
    for now in 500..900 {
        net.poll(now);
        received += net.tcp_read(server, &mut buffer[received..]).expect("read");
        if received == 5 {
            break;
        }
    }
    assert_eq!(&buffer[..received], b"hello");
    assert_eq!(net.tcp_pending(server), 0);

    // Server -> client (echo).
    assert_eq!(net.tcp_write(server, b"world").expect("write"), 5);
    let mut echo = [0u8; 8];
    let mut echoed = 0;
    for now in 900..1300 {
        net.poll(now);
        echoed += net.tcp_read(client, &mut echo[echoed..]).expect("read");
        if echoed == 5 {
            break;
        }
    }
    assert_eq!(&echo[..echoed], b"world");

    // Graceful close on both halves.
    net.tcp_close(client);
    net.tcp_close(server);
    for now in 1300..2000 {
        net.poll(now);
        if matches!(
            net.tcp_state(client),
            TcpState::Closed | TcpState::TimeWait | TcpState::FinWait2
        ) && matches!(
            net.tcp_state(server),
            TcpState::Closed | TcpState::TimeWait | TcpState::CloseWait
        ) {
            break;
        }
    }
    assert_ne!(net.tcp_state(client), TcpState::Established);
    assert_ne!(net.tcp_state(server), TcpState::Established);
}

#[test]
fn udp_roundtrip_loopback() {
    let mut net = loopback();
    net.poll(0);
    let own = net.ip().expect("ip");
    let a = net.udp_bind(6000).expect("bind a");
    let b = net.udp_bind(6001).expect("bind b");

    net.udp_send(a, own, 6001, b"ping").expect("send");
    let mut buffer = [0u8; 32];
    let mut from = None;
    for now in 1..200 {
        net.poll(now);
        if let Some((n, endpoint)) = net.udp_recv(b, &mut buffer).expect("recv") {
            assert_eq!(&buffer[..n], b"ping");
            from = Some(endpoint);
            break;
        }
    }
    let from = from.expect("datagram at b");

    let peer = match from.addr {
        IpAddress::Ipv4(peer) => peer,
    };
    net.udp_send(b, peer, from.port, b"pong").expect("reply");
    let mut reply = [0u8; 32];
    let mut got = None;
    for now in 200..400 {
        net.poll(now);
        if let Some((n, _)) = net.udp_recv(a, &mut reply).expect("recv") {
            got = Some(n);
            break;
        }
    }
    let n = got.expect("datagram at a");
    assert_eq!(&reply[..n], b"pong");
}

#[test]
fn poll_time_accounting() {
    let mut net = loopback();
    net.poll(1_000);
    let request = net.ping(LOOPBACK_IP).expect("ping");
    let mut rtt = None;
    for now in 1_001..1_400 {
        net.poll(now);
        if let Some(reply) = net.ping_result(request) {
            rtt = Some(reply.rtt_ms);
            break;
        }
    }
    let rtt = rtt.expect("reply");
    // The sent timestamp was 1000 ms, the reply is observed at most 399 ms
    // later; RTT accounting must stay within the polled window.
    assert!(rtt <= 399, "rtt {} out of window", rtt);
    // A settled interface has no immediate work for a while.
    let delay = net.poll_delay_ms(1_500);
    assert!(delay.is_none() || delay.unwrap() <= 60_000);
}
