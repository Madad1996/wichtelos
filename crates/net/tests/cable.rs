//! Host tests with two stacks connected by a virtual Ethernet cable.
//!
//! Unlike the single-interface `Loopback` tests, this exercises ARP, two
//! independent address configurations and real request/response traffic
//! between 10.0.2.15 and 10.0.2.16 without any hardware.

mod common;

use common::cable_pair;
use rkos_net::{Network, TcpState};
use smoltcp::wire::{IpAddress, Ipv4Address};

const IP_A: Ipv4Address = Ipv4Address::new(10, 0, 2, 15);
const IP_B: Ipv4Address = Ipv4Address::new(10, 0, 2, 16);

fn stack_pair() -> (Network<common::CableEnd>, Network<common::CableEnd>) {
    let (a_dev, b_dev) = cable_pair();
    let a_mac = a_dev.mac();
    let b_mac = b_dev.mac();
    let mut a = Network::over(a_dev, a_mac).expect("stack a");
    let mut b = Network::over(b_dev, b_mac).expect("stack b");
    a.set_static(IP_A, 24, Ipv4Address::new(10, 0, 2, 2));
    b.set_static(IP_B, 24, Ipv4Address::new(10, 0, 2, 2));
    a.poll(0);
    b.poll(0);
    (a, b)
}

#[test]
fn icmp_echo_across_cable() {
    let (mut a, mut b) = stack_pair();
    let request = a.ping(IP_B).expect("ping");
    let mut reply = None;
    for now in 1..600 {
        a.poll(now);
        b.poll(now);
        if let Some(result) = a.ping_result(request) {
            reply = Some(result);
            break;
        }
    }
    let reply = reply.expect("ICMP reply from the peer");
    assert_eq!(reply.target, IP_B);
    assert!(reply.rtt_ms < 600);
}

#[test]
fn tcp_connect_echo_close_across_cable() {
    let (mut a, mut b) = stack_pair();
    let mut listener = b.tcp_listen(5555).expect("listen");
    let client = a.tcp_connect(IP_B, 5555).expect("connect");

    let mut server = None;
    for now in 1..1_000 {
        a.poll(now);
        b.poll(now);
        if server.is_none() {
            server = b.tcp_accept(&mut listener);
        }
        if let Some(server) = server {
            if a.tcp_connected(client) && b.tcp_connected(server) {
                break;
            }
        }
        assert!(now < 999, "handshake did not complete");
    }
    let server = server.expect("accepted");
    assert!(a.tcp_connected(client));

    assert_eq!(a.tcp_write(client, b"hello cable").expect("write"), 11);
    let mut buffer = [0u8; 16];
    let mut received = 0;
    for now in 1_000..2_000 {
        a.poll(now);
        b.poll(now);
        received += b.tcp_read(server, &mut buffer[received..]).expect("read");
        if received == 11 {
            break;
        }
    }
    assert_eq!(&buffer[..received], b"hello cable");

    assert_eq!(b.tcp_write(server, b"hello host").expect("write"), 10);
    let mut echo = [0u8; 16];
    let mut echoed = 0;
    for now in 2_000..3_000 {
        a.poll(now);
        b.poll(now);
        echoed += a.tcp_read(client, &mut echo[echoed..]).expect("read");
        if echoed == 10 {
            break;
        }
    }
    assert_eq!(&echo[..echoed], b"hello host");

    a.tcp_close(client);
    b.tcp_close(server);
    for now in 3_000..4_000 {
        a.poll(now);
        b.poll(now);
    }
    assert_ne!(a.tcp_state(client), TcpState::Established);
    assert_ne!(b.tcp_state(server), TcpState::Established);
}

#[test]
fn udp_roundtrip_across_cable() {
    let (mut a, mut b) = stack_pair();
    let ua = a.udp_bind(7000).expect("bind a");
    let ub = b.udp_bind(7001).expect("bind b");

    a.udp_send(ua, IP_B, 7001, b"ping").expect("send");
    let mut buffer = [0u8; 32];
    let mut from = None;
    for now in 1..500 {
        a.poll(now);
        b.poll(now);
        if let Some((n, endpoint)) = b.udp_recv(ub, &mut buffer).expect("recv") {
            assert_eq!(&buffer[..n], b"ping");
            from = Some(endpoint);
            break;
        }
    }
    let from = from.expect("datagram at b");
    let IpAddress::Ipv4(peer) = from.addr;

    b.udp_send(ub, peer, from.port, b"pong").expect("reply");
    let mut reply = [0u8; 32];
    let mut got = None;
    for now in 500..1_000 {
        a.poll(now);
        b.poll(now);
        if let Some((n, _)) = a.udp_recv(ua, &mut reply).expect("recv") {
            got = Some(n);
            break;
        }
    }
    let n = got.expect("datagram at a");
    assert_eq!(&reply[..n], b"pong");
}
