//! Minimal DNS stub: query encoding and answer parsing.
//!
//! Only what `getaddrinfo` needs on rkos: `A` (IPv4) and `AAAA` (IPv6)
//! records over UDP. No EDNS, no name compression *writing*, no caching.
//! Responses are parsed defensively — a malformed packet is an error, never a
//! panic, and name-compression pointers are followed with a jump limit.
//!
//! The module is `std`-free (`core::net` only) so it is unit-tested on the
//! host; the UDP transport lives in `resolve.rs`.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Maximum number of addresses returned by one lookup.
pub const MAX_ADDRS: usize = 8;
/// Maximum size of a DNS query (well below the 512-byte UDP default).
pub const MAX_QUERY: usize = 256;
/// DNS record type `A` (IPv4).
pub const TYPE_A: u16 = 1;
/// DNS record type `AAAA` (IPv6).
pub const TYPE_AAAA: u16 = 28;

/// Errors of the stub resolver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DnsError {
    /// The name is empty, has an empty/oversized label or exceeds 255 bytes.
    BadName,
    /// The output/query buffer is too small.
    NoSpace,
    /// The packet is shorter than its headers claim.
    Truncated,
    /// The transaction id does not match the query.
    BadId,
    /// The QR bit is not set (not a response).
    NotAResponse,
    /// The server returned a non-zero RCODE.
    Rcode(u8),
    /// No address record of the requested type was present.
    NoAnswers,
}

/// Encode a DNS query for `name` into `buf`; returns the packet length.
///
/// `qtype` is [`TYPE_A`] or [`TYPE_AAAA`]. The name may carry one trailing
/// dot (`example.com.`), which is stripped.
pub fn build_query(name: &str, qtype: u16, id: u16, buf: &mut [u8]) -> Result<usize, DnsError> {
    if buf.len() < 12 {
        return Err(DnsError::NoSpace);
    }
    let mut len = 12usize;
    // Header: id, flags (RD), qdcount = 1, ancount = nscount = arcount = 0.
    buf[0..2].copy_from_slice(&id.to_be_bytes());
    buf[2..4].copy_from_slice(&0x0100u16.to_be_bytes());
    buf[4..6].copy_from_slice(&1u16.to_be_bytes());
    buf[6..12].fill(0);

    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() {
        // Root query: a single zero byte.
        if len + 1 > buf.len() {
            return Err(DnsError::NoSpace);
        }
        buf[len] = 0;
        len += 1;
    } else {
        let mut total = 0usize;
        for label in name.split('.') {
            if label.is_empty() || label.len() > 63 {
                return Err(DnsError::BadName);
            }
            total += label.len() + 1;
            if total > 255 {
                return Err(DnsError::BadName);
            }
            if len + 1 + label.len() > buf.len() {
                return Err(DnsError::NoSpace);
            }
            buf[len] = label.len() as u8;
            len += 1;
            buf[len..len + label.len()].copy_from_slice(label.as_bytes());
            len += label.len();
        }
        if len + 1 > buf.len() {
            return Err(DnsError::NoSpace);
        }
        buf[len] = 0;
        len += 1;
    }

    if len + 4 > buf.len() {
        return Err(DnsError::NoSpace);
    }
    buf[len..len + 2].copy_from_slice(&qtype.to_be_bytes());
    buf[len + 2..len + 4].copy_from_slice(&1u16.to_be_bytes()); // QCLASS IN
    Ok(len + 4)
}

fn u16_at(buf: &[u8], at: usize) -> Result<u16, DnsError> {
    let bytes = buf.get(at..at + 2).ok_or(DnsError::Truncated)?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn u32_at(buf: &[u8], at: usize) -> Result<u32, DnsError> {
    let bytes = buf.get(at..at + 4).ok_or(DnsError::Truncated)?;
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Skip a (possibly compressed) DNS name; returns the offset after it.
fn skip_name(buf: &[u8], mut at: usize) -> Result<usize, DnsError> {
    let mut jumps = 0usize;
    loop {
        let length = *buf.get(at).ok_or(DnsError::Truncated)?;
        match length & 0xC0 {
            0x00 => {
                at += 1;
                if length == 0 {
                    return Ok(at);
                }
                at = at
                    .checked_add(length as usize)
                    .ok_or(DnsError::Truncated)?;
                if at > buf.len() {
                    return Err(DnsError::Truncated);
                }
            }
            0xC0 => {
                // Compression pointer: two bytes, follow it to continue, but
                // return the offset *after* the pointer.
                let after = at + 2;
                if after > buf.len() {
                    return Err(DnsError::Truncated);
                }
                jumps += 1;
                if jumps > 32 {
                    return Err(DnsError::Truncated);
                }
                let pointer = (((length & 0x3F) as usize) << 8) | *buf.get(at + 1).ok_or(DnsError::Truncated)? as usize;
                if pointer >= buf.len() {
                    return Err(DnsError::Truncated);
                }
                return Ok(after);
            }
            _ => return Err(DnsError::Truncated),
        }
    }
}

/// Parse a DNS response and append matching address records to `out`.
///
/// Returns the number of addresses written. `id` must match the query id.
/// Records of other types are skipped; more than `out.len()` answers are
/// truncated silently.
pub fn parse_response(
    buf: &[u8],
    id: u16,
    out: &mut [IpAddr; MAX_ADDRS],
) -> Result<usize, DnsError> {
    if buf.len() < 12 {
        return Err(DnsError::Truncated);
    }
    let got_id = u16_at(buf, 0)?;
    if got_id != id {
        return Err(DnsError::BadId);
    }
    let flags = u16_at(buf, 2)?;
    if flags & 0x8000 == 0 {
        return Err(DnsError::NotAResponse);
    }
    let rcode = (flags & 0x000F) as u8;
    if rcode != 0 {
        return Err(DnsError::Rcode(rcode));
    }
    let qdcount = u16_at(buf, 4)? as usize;
    let ancount = u16_at(buf, 6)? as usize;

    let mut at = 12usize;
    for _ in 0..qdcount {
        at = skip_name(buf, at)?;
        at = at.checked_add(4).ok_or(DnsError::Truncated)?; // qtype + qclass
        if at > buf.len() {
            return Err(DnsError::Truncated);
        }
    }

    let mut written = 0usize;
    for _ in 0..ancount {
        at = skip_name(buf, at)?;
        let rtype = u16_at(buf, at)?;
        let class = u16_at(buf, at + 2)?;
        at = at.checked_add(8).ok_or(DnsError::Truncated)?; // type+class+ttl
        let rdlength = u16_at(buf, at)? as usize;
        at = at.checked_add(2).ok_or(DnsError::Truncated)?;
        let rdata_end = at.checked_add(rdlength).ok_or(DnsError::Truncated)?;
        if rdata_end > buf.len() {
            return Err(DnsError::Truncated);
        }
        if class == 1 && written < out.len() {
            match (rtype, rdlength) {
                (TYPE_A, 4) => {
                    let mut octets = [0u8; 4];
                    octets.copy_from_slice(&buf[at..at + 4]);
                    out[written] = IpAddr::V4(Ipv4Addr::from(octets));
                    written += 1;
                }
                (TYPE_AAAA, 16) => {
                    let mut octets = [0u8; 16];
                    octets.copy_from_slice(&buf[at..at + 16]);
                    out[written] = IpAddr::V6(Ipv6Addr::from(octets));
                    written += 1;
                }
                _ => {}
            }
        }
        at = rdata_end;
    }

    if written == 0 {
        return Err(DnsError::NoAnswers);
    }
    Ok(written)
}

/// Parse the first `nameserver` entry of a resolv.conf file.
pub fn parse_nameserver(contents: &str) -> Option<IpAddr> {
    for line in contents.lines() {
        let line = line.split('#').next().unwrap_or("");
        let mut fields = line.split_whitespace();
        if fields.next() == Some("nameserver") {
            if let Some(addr) = fields.next() {
                if let Ok(ip) = addr.parse::<IpAddr>() {
                    return Some(ip);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_bytes_for_example_com() {
        let mut buf = [0u8; MAX_QUERY];
        let len = build_query("example.com", TYPE_A, 0x1234, &mut buf).unwrap();
        assert_eq!(len, 29);
        assert_eq!(&buf[0..2], &[0x12, 0x34]);
        assert_eq!(&buf[2..4], &[0x01, 0x00]); // recursion desired
        assert_eq!(&buf[4..6], &[0x00, 0x01]); // one question
        assert_eq!(&buf[12..13], &[7]);
        assert_eq!(&buf[13..20], b"example");
        assert_eq!(&buf[20..21], &[3]);
        assert_eq!(&buf[21..24], b"com");
        assert_eq!(buf[24], 0);
        assert_eq!(&buf[25..27], &[0, 1]); // QTYPE A
        assert_eq!(&buf[27..29], &[0, 1]); // QCLASS IN
    }

    #[test]
    fn query_accepts_trailing_dot_and_aaaa() {
        let mut a = [0u8; MAX_QUERY];
        let mut b = [0u8; MAX_QUERY];
        let la = build_query("example.com.", TYPE_A, 7, &mut a).unwrap();
        let lb = build_query("example.com", TYPE_A, 7, &mut b).unwrap();
        assert_eq!(a[..la], b[..lb]);
        let len = build_query("::", TYPE_AAAA, 1, &mut b).unwrap(); // ":" is a valid label byte
        assert!(len > 12);
    }

    #[test]
    fn rejects_bad_names() {
        let mut buf = [0u8; MAX_QUERY];
        assert_eq!(build_query("", TYPE_A, 1, &mut buf).unwrap(), 17); // root query: 12 + 1 + 4
        assert_eq!(build_query("a..b", TYPE_A, 1, &mut buf), Err(DnsError::BadName));
        let long = "a".repeat(64);
        assert_eq!(build_query(&long, TYPE_A, 1, &mut buf), Err(DnsError::BadName));
        let too_long = "a.".repeat(130);
        let mut big = [0u8; 512];
        assert_eq!(build_query(&too_long, TYPE_A, 1, &mut big), Err(DnsError::BadName));
        let mut tiny = [0u8; 8];
        assert_eq!(build_query("a", TYPE_A, 1, &mut tiny), Err(DnsError::NoSpace));
    }

    fn response(id: u16, flags: u16, ancount: u16, answers: &[u8]) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&id.to_be_bytes());
        p.extend_from_slice(&flags.to_be_bytes());
        p.extend_from_slice(&1u16.to_be_bytes()); // qdcount
        p.extend_from_slice(&ancount.to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 0]); // nscount, arcount
        // question: example.com A IN
        p.extend_from_slice(&[7]);
        p.extend_from_slice(b"example");
        p.extend_from_slice(&[3]);
        p.extend_from_slice(b"com");
        p.push(0);
        p.extend_from_slice(&[0, 1, 0, 1]);
        p.extend_from_slice(answers);
        p
    }

    fn a_record(name_pointer: [u8; 2], octets: [u8; 4]) -> Vec<u8> {
        let mut r = Vec::new();
        r.extend_from_slice(&name_pointer);
        r.extend_from_slice(&1u16.to_be_bytes()); // type A
        r.extend_from_slice(&1u16.to_be_bytes()); // class IN
        r.extend_from_slice(&60u32.to_be_bytes()); // ttl
        r.extend_from_slice(&4u16.to_be_bytes()); // rdlength
        r.extend_from_slice(&octets);
        r
    }

    #[test]
    fn parses_compressed_a_record() {
        let answer = a_record([0xC0, 12], [127, 0, 0, 1]);
        let packet = response(0x1234, 0x8180, 1, &answer);
        let mut out = [IpAddr::V4(Ipv4Addr::UNSPECIFIED); MAX_ADDRS];
        let n = parse_response(&packet, 0x1234, &mut out).unwrap();
        assert_eq!(n, 1);
        assert_eq!(out[0], "127.0.0.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn parses_multiple_records_and_skips_others() {
        let mut answers = Vec::new();
        answers.extend(a_record([0xC0, 12], [10, 0, 2, 15]));
        // AAAA record
        answers.extend_from_slice(&[0xC0, 12, 0, 28, 0, 1, 0, 0, 0, 60, 0, 16]);
        answers.extend_from_slice(&[0u8; 15]);
        answers.push(1);
        answers.extend(a_record([0xC0, 12], [10, 0, 2, 16]));
        let packet = response(9, 0x8180, 3, &answers);
        let mut out = [IpAddr::V4(Ipv4Addr::UNSPECIFIED); MAX_ADDRS];
        let n = parse_response(&packet, 9, &mut out).unwrap();
        assert_eq!(n, 3);
        assert_eq!(out[0].to_string(), "10.0.2.15");
        assert_eq!(out[1].to_string(), "::1");
        assert_eq!(out[2].to_string(), "10.0.2.16");
    }

    #[test]
    fn rejects_wrong_id_rcode_and_truncation() {
        let mut out = [IpAddr::V4(Ipv4Addr::UNSPECIFIED); MAX_ADDRS];
        let answer = a_record([0xC0, 12], [1, 2, 3, 4]);
        let packet = response(1, 0x8180, 1, &answer);
        assert_eq!(parse_response(&packet, 2, &mut out), Err(DnsError::BadId));

        let nx = response(1, 0x8183, 0, &[]); // NXDOMAIN
        assert_eq!(parse_response(&nx, 1, &mut out), Err(DnsError::Rcode(3)));

        let no_answer = response(1, 0x8180, 0, &[]);
        assert_eq!(parse_response(&no_answer, 1, &mut out), Err(DnsError::NoAnswers));

        assert_eq!(parse_response(&packet[..10], 1, &mut out), Err(DnsError::Truncated));
        let mut short = packet.clone();
        short.truncate(packet.len() - 2);
        assert_eq!(parse_response(&short, 1, &mut out), Err(DnsError::Truncated));
    }

    #[test]
    fn parses_resolv_conf() {
        assert_eq!(
            parse_nameserver("# comment\nnameserver 10.0.2.3\nnameserver 1.1.1.1\n"),
            Some("10.0.2.3".parse().unwrap())
        );
        assert_eq!(parse_nameserver("search example.com\n"), None);
        assert_eq!(parse_nameserver("nameserver not-an-ip\n"), None);
    }
}
