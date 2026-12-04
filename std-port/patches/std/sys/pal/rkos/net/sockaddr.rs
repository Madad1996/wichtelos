//! `sockaddr_in` / `sockaddr_in6` encoding for the rkos PAL.
//!
//! The module is deliberately free of `std`-internal paths: it only uses
//! [`core::net`] and plain byte buffers, so the same file can be unit-tested on
//! the host (see `std-port/host-tests`) and compiled into `std`.
//!
//! Layouts (Linux AArch64 / asm-generic):
//!
//! ```text
//! struct sockaddr_in  { u16 sin_family; u16 sin_port(BE); u32 sin_addr; u8 zero[8]; }  // 16
//! struct sockaddr_in6 { u16 sin6_family; u16 sin6_port(BE); u32 flowinfo; u8 addr[16]; u32 scope_id; } // 28
//! struct sockaddr_storage { u16 ss_family; u8 pad[126]; }                              // 128
//! ```
//!
//! Ports are big-endian on the wire, addresses are stored in network byte
//! order. Encoding into a `[u8; 128]` avoids `unsafe` transmutes entirely.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

/// `AF_INET`.
pub const AF_INET: i32 = 2;
/// `AF_INET6`.
pub const AF_INET6: i32 = 10;
/// `sizeof(struct sockaddr_in)`.
pub const SOCKADDR_IN_SIZE: usize = 16;
/// `sizeof(struct sockaddr_in6)`.
pub const SOCKADDR_IN6_SIZE: usize = 28;
/// `sizeof(struct sockaddr_storage)`.
pub const SOCKADDR_STORAGE_SIZE: usize = 128;

/// A decoded socket address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SockAddr {
    /// IPv4 address and port.
    V4 { addr: [u8; 4], port: u16 },
    /// IPv6 address, port, flow information and scope id.
    V6 {
        addr: [u8; 16],
        port: u16,
        flowinfo: u32,
        scope_id: u32,
    },
}

impl SockAddr {
    /// `AF_INET` or `AF_INET6`.
    pub const fn family(&self) -> i32 {
        match self {
            SockAddr::V4 { .. } => AF_INET,
            SockAddr::V6 { .. } => AF_INET6,
        }
    }

    /// The port in host byte order.
    pub const fn port(&self) -> u16 {
        match self {
            SockAddr::V4 { port, .. } | SockAddr::V6 { port, .. } => *port,
        }
    }

    /// Set the port (host byte order).
    pub fn set_port(&mut self, new_port: u16) {
        match self {
            SockAddr::V4 { port, .. } | SockAddr::V6 { port, .. } => *port = new_port,
        }
    }

    /// Convert to the public `core::net` type.
    pub fn to_socket_addr(self) -> SocketAddr {
        match self {
            SockAddr::V4 { addr, port } => {
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(addr), port))
            }
            SockAddr::V6 {
                addr,
                port,
                flowinfo,
                scope_id,
            } => SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(addr),
                port,
                flowinfo,
                scope_id,
            )),
        }
    }

    /// Build from the public `core::net` type.
    pub fn from_socket_addr(addr: SocketAddr) -> Self {
        match addr {
            SocketAddr::V4(v4) => SockAddr::V4 {
                addr: v4.ip().octets(),
                port: v4.port(),
            },
            SocketAddr::V6(v6) => SockAddr::V6 {
                addr: v6.ip().octets(),
                port: v6.port(),
                flowinfo: v6.flowinfo(),
                scope_id: v6.scope_id(),
            },
        }
    }

    /// Build the IPv4 wildcard address (`0.0.0.0:port`).
    pub const fn any_v4(port: u16) -> Self {
        SockAddr::V4 {
            addr: [0; 4],
            port,
        }
    }

    /// Encode into the first bytes of `out`; returns the encoded length.
    ///
    /// Returns `None` when `out` is too small (never panics).
    pub fn encode(self, out: &mut [u8; SOCKADDR_STORAGE_SIZE]) -> Option<usize> {
        out.fill(0);
        match self {
            SockAddr::V4 { addr, port } => {
                out[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
                out[2..4].copy_from_slice(&port.to_be_bytes());
                out[4..8].copy_from_slice(&addr);
                Some(SOCKADDR_IN_SIZE)
            }
            SockAddr::V6 {
                addr,
                port,
                flowinfo,
                scope_id,
            } => {
                out[0..2].copy_from_slice(&(AF_INET6 as u16).to_le_bytes());
                out[2..4].copy_from_slice(&port.to_be_bytes());
                out[4..8].copy_from_slice(&flowinfo.to_le_bytes());
                out[8..24].copy_from_slice(&addr);
                out[24..28].copy_from_slice(&scope_id.to_le_bytes());
                Some(SOCKADDR_IN6_SIZE)
            }
        }
    }

    /// Encode into a fresh buffer.
    pub fn encode_new(self) -> Option<([u8; SOCKADDR_STORAGE_SIZE], usize)> {
        let mut raw = [0u8; SOCKADDR_STORAGE_SIZE];
        let len = self.encode(&mut raw)?;
        Some((raw, len))
    }

    /// Decode a `sockaddr` of `len` bytes.
    ///
    /// `len` is the value the kernel reported; trailing bytes are ignored.
    pub fn decode(raw: &[u8], len: usize) -> Option<Self> {
        if len < 2 || raw.len() < len {
            return None;
        }
        let family = u16::from_le_bytes([raw[0], raw[1]]) as i32;
        match family {
            AF_INET => {
                if len < SOCKADDR_IN_SIZE {
                    return None;
                }
                let port = u16::from_be_bytes([raw[2], raw[3]]);
                let mut addr = [0u8; 4];
                addr.copy_from_slice(&raw[4..8]);
                Some(SockAddr::V4 { addr, port })
            }
            AF_INET6 => {
                if len < SOCKADDR_IN6_SIZE {
                    return None;
                }
                let port = u16::from_be_bytes([raw[2], raw[3]]);
                let flowinfo = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
                let mut addr = [0u8; 16];
                addr.copy_from_slice(&raw[8..24]);
                let scope_id = u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]);
                Some(SockAddr::V6 {
                    addr,
                    port,
                    flowinfo,
                    scope_id,
                })
            }
            _ => None,
        }
    }

    /// Decode a `sockaddr` into [`SocketAddr`].
    pub fn decode_socket_addr(raw: &[u8], len: usize) -> Option<SocketAddr> {
        Self::decode(raw, len).map(Self::to_socket_addr)
    }
}

/// Encode a [`SocketAddr`] into `out`; returns the encoded length.
pub fn encode_socket_addr(addr: &SocketAddr, out: &mut [u8; SOCKADDR_STORAGE_SIZE]) -> usize {
    // Both `SocketAddr` variants fit; `expect` is unreachable and keeps the
    // signature simple for callers in the PAL.
    SockAddr::from_socket_addr(*addr)
        .encode(out)
        .expect("sockaddr_storage is large enough")
}

/// Decode a `sockaddr` into a [`SocketAddr`].
pub fn decode_socket_addr(raw: &[u8], len: usize) -> Option<SocketAddr> {
    SockAddr::decode(raw, len).map(SockAddr::to_socket_addr)
}

/// The address family stored in a raw `sockaddr` (without validating `len`).
pub fn family(raw: &[u8]) -> Option<i32> {
    if raw.len() < 2 {
        return None;
    }
    Some(u16::from_le_bytes([raw[0], raw[1]]) as i32)
}

/// Whether `addr` is an IPv4 unspecified address (`0.0.0.0`).
pub fn is_unspecified_v4(addr: &IpAddr) -> bool {
    matches!(addr, IpAddr::V4(v4) if v4.is_unspecified())
}

/// Convenience: build a `SocketAddr` from octets and a port.
pub const fn v4(octets: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_layout_is_little_family_big_port() {
        let mut raw = [0u8; SOCKADDR_STORAGE_SIZE];
        let len = SockAddr::from_socket_addr("127.0.0.1:8080".parse().unwrap())
            .encode(&mut raw)
            .unwrap();
        assert_eq!(len, 16);
        assert_eq!(&raw[0..2], &[0x02, 0x00]); // AF_INET little endian
        assert_eq!(&raw[2..4], &[0x1f, 0x90]); // 8080 big endian
        assert_eq!(&raw[4..8], &[127, 0, 0, 1]);
        assert_eq!(&raw[8..16], &[0u8; 8]);
    }

    #[test]
    fn ipv6_layout() {
        let mut raw = [0u8; SOCKADDR_STORAGE_SIZE];
        let len = SockAddr::from_socket_addr("[::1]:80".parse().unwrap())
            .encode(&mut raw)
            .unwrap();
        assert_eq!(len, 28);
        assert_eq!(&raw[0..2], &[0x0a, 0x00]); // AF_INET6
        assert_eq!(&raw[2..4], &[0x00, 0x50]); // port 80
        assert_eq!(&raw[8..24], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn ipv4_roundtrip() {
        for text in ["0.0.0.0:0", "127.0.0.1:8080", "10.0.2.15:5555", "255.255.255.255:65535"] {
            let addr: SocketAddr = text.parse().unwrap();
            let (raw, len) = SockAddr::from_socket_addr(addr).encode_new().unwrap();
            assert_eq!(SockAddr::decode(&raw, len).unwrap().to_socket_addr(), addr);
        }
    }

    #[test]
    fn ipv6_roundtrip_keeps_flow_and_scope() {
        let addr: SocketAddr = "[fe80::1%7]:4321".parse().unwrap();
        let (raw, len) = SockAddr::from_socket_addr(addr).encode_new().unwrap();
        assert_eq!(SockAddr::decode(&raw, len).unwrap().to_socket_addr(), addr);
    }

    #[test]
    fn decode_rejects_truncated_and_unknown_family() {
        let (raw, _) = SockAddr::any_v4(1).encode_new().unwrap();
        assert!(SockAddr::decode(&raw, 1).is_none());
        assert!(SockAddr::decode(&raw, 15).is_none());
        let mut bad = raw;
        bad[0..2].copy_from_slice(&99u16.to_le_bytes());
        assert!(SockAddr::decode(&bad, 16).is_none());
        assert_eq!(family(&raw), Some(AF_INET));
        assert_eq!(family(&[]), None);
    }

    #[test]
    fn sockaddr_in_size_matches_the_abi() {
        let mut raw = [0u8; SOCKADDR_STORAGE_SIZE];
        assert_eq!(SockAddr::any_v4(0).encode(&mut raw), Some(16));
        assert_eq!(SOCKADDR_IN_SIZE, 16);
        assert_eq!(SOCKADDR_IN6_SIZE, 28);
        assert_eq!(SOCKADDR_STORAGE_SIZE, 128);
    }

    #[test]
    fn port_setter_works_for_both_families() {
        let mut v4 = SockAddr::any_v4(1);
        v4.set_port(9);
        assert_eq!(v4.port(), 9);
        let mut v6 = SockAddr::from_socket_addr("[::]:0".parse().unwrap());
        v6.set_port(9);
        assert_eq!(v6.port(), 9);
    }
}
