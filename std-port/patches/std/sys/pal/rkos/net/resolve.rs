//! Host name resolution for the rkos PAL: numeric addresses, `/etc/hosts`
//! and a small DNS stub over UDP.
//!
//! Resolution order (like a minimal libc):
//!
//! 1. a literal IPv4/IPv6 address,
//! 2. `localhost` (always `127.0.0.1`, even without `/etc/hosts`),
//! 3. `/etc/hosts` (case-insensitive, aliases supported),
//! 4. a DNS `A` query to the nameserver from `/etc/resolv.conf`, falling back
//!    to QEMU's user-network DNS `10.0.2.3`.
//!
//! Every step is best-effort: unreadable files are skipped, DNS failures are
//! reported as `io::Error` only after all sources are exhausted. While the
//! kernel has no `AF_INET` sockets, step 4 fails with `EAFNOSUPPORT`; literal
//! addresses and `/etc/hosts` keep working.

use crate::ffi::CString;
use crate::io;
use crate::net::{IpAddr, Ipv4Addr, SocketAddr};
use crate::vec::Vec;

use rkos_sys::abi;
use rkos_sys::fs;
use rkos_sys::net as sysnet;
use rkos_sys::net::SockAddrBuf;

use super::dns::{self, MAX_ADDRS, TYPE_A};
use super::hosts;
use super::sockaddr::SockAddr;

/// DNS server of QEMU's user-mode network (`-netdev user`).
pub const DEFAULT_NAMESERVER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// Read timeout for one DNS exchange.
pub const DNS_TIMEOUT_SECS: i64 = 2;
/// Upper bound of addresses returned by one lookup.
pub const MAX_RESULTS: usize = 16;

fn errno_to_io(errno: rkos_sys::Errno) -> io::Error {
    io::Error::from_raw_os_error(errno.raw())
}

/// Read a whole file into memory; `None` when it cannot be opened/read.
///
/// Used for `/etc/hosts`, `/etc/resolv.conf` and `/etc/hostname`; the size is
/// capped at 64 KiB so a broken file cannot exhaust the heap.
pub fn read_file(path: &str) -> Option<Vec<u8>> {
    let c_path = CString::new(path).ok()?;
    let fd = fs::open(&c_path, abi::O_RDONLY | abi::O_CLOEXEC, 0).ok()?;
    let mut out = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match fs::read(fd, &mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&chunk[..n]);
                if out.len() >= 64 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = fs::close(fd);
    Some(out)
}

/// Read a UTF-8 text file, or `None`.
fn read_text(path: &str) -> Option<Vec<u8>> {
    read_file(path)
}

/// The configured DNS server: `/etc/resolv.conf` first, then
/// [`DEFAULT_NAMESERVER`].
pub fn nameserver() -> Ipv4Addr {
    read_text("/etc/resolv.conf")
        .and_then(|bytes| core::str::from_utf8(&bytes).ok().map(|text| dns::parse_nameserver(text)))
        .flatten()
        .and_then(|ip| match ip {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .unwrap_or(DEFAULT_NAMESERVER)
}

fn query_id() -> u16 {
    // A simple, collision-tolerant id: pid mixed with the low clock bits.
    let mut now = rkos_sys::time::Timespec::default();
    let nanos = rkos_sys::time::clock_gettime(abi::CLOCK_MONOTONIC, &mut now)
        .map(|()| now.as_nanos())
        .unwrap_or(0);
    let pid = rkos_sys::process::getpid() as i64;
    (pid.wrapping_mul(31).wrapping_add(nanos)) as u16
}

fn dns_lookup(host: &str) -> io::Result<Vec<IpAddr>> {
    let server = nameserver();
    let fd = sysnet::socket(abi::AF_INET, abi::SOCK_DGRAM | abi::SOCK_CLOEXEC, 0).map_err(errno_to_io)?;

    let result = (|| {
        sysnet::setsockopt_timeval(fd, abi::SOL_SOCKET, abi::SO_RCVTIMEO, DNS_TIMEOUT_SECS, 0)
            .map_err(errno_to_io)?;
        let mut server_addr = [0u8; 128];
        SockAddr::V4 {
            addr: server.octets(),
            port: 53,
        }
        .encode(&mut server_addr)
        .expect("sockaddr_storage is large enough");
        let server_addr = SockAddrBuf::from_bytes(&server_addr[..16]).expect("16 <= 128");
        sysnet::connect(fd, &server_addr).map_err(errno_to_io)?;

        let id = query_id();
        let mut query = [0u8; dns::MAX_QUERY];
        let len = dns::build_query(host, TYPE_A, id, &mut query)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid host name"))?;
        sysnet::send_connected(fd, &query[..len], 0).map_err(errno_to_io)?;

        let mut packet = [0u8; 512];
        for _ in 0..2 {
            let n = match sysnet::recv_connected(fd, &mut packet, 0) {
                Ok(n) => n,
                Err(e) if e == rkos_sys::Errno::EAGAIN || e == rkos_sys::Errno::EINTR => continue,
                Err(e) => return Err(errno_to_io(e)),
            };
            let mut addrs = [IpAddr::V4(Ipv4Addr::UNSPECIFIED); MAX_ADDRS];
            if let Ok(count) = dns::parse_response(&packet[..n], id, &mut addrs) {
                return Ok(addrs[..count].to_vec());
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "DNS query timed out",
        ))
    })();

    let _ = fs::close(fd);
    result
}

/// Resolve `host` to IP addresses.
///
/// Literal addresses and `/etc/hosts` never touch the network; everything else
/// goes through the DNS stub. IPv6 results are only produced for literal
/// addresses because the rkos network stack is IPv4-only.
pub fn lookup_ips(host: &str) -> io::Result<Vec<IpAddr>> {
    if host.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty host name",
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let mut one = Vec::new();
        one.push(ip);
        return Ok(one);
    }

    let mut out: Vec<IpAddr> = Vec::new();
    if host.eq_ignore_ascii_case("localhost") {
        out.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    if let Some(bytes) = read_text("/etc/hosts") {
        if let Ok(text) = core::str::from_utf8(&bytes) {
            let mut found = [IpAddr::V4(Ipv4Addr::UNSPECIFIED); MAX_ADDRS];
            let count = hosts::lookup(text, host, &mut found);
            for ip in &found[..count] {
                if !out.contains(ip) {
                    out.push(*ip);
                }
            }
        }
    }
    if out.is_empty() {
        out = dns_lookup(host)?;
    }
    if out.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "failed to lookup address information",
        ));
    }
    out.truncate(MAX_RESULTS);
    Ok(out)
}

/// `getaddrinfo` replacement: resolve `host` and pair the addresses with
/// `port`.
pub fn lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok(lookup_ips(host)?
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect())
}

/// The system host name from `/etc/hostname`, falling back to `"rkos"`.
pub fn hostname() -> Vec<u8> {
    read_text("/etc/hostname")
        .and_then(|bytes| hosts::hostname(core::str::from_utf8(&bytes).ok()?).map(|s| s.as_bytes().to_vec()))
        .unwrap_or_else(|| b"rkos".to_vec())
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_nameserver_is_qemu() {
        assert_eq!(super::DEFAULT_NAMESERVER.octets(), [10, 0, 2, 3]);
    }
}
