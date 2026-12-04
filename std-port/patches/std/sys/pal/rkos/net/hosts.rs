//! `/etc/hosts` parsing for the rkos stub resolver.
//!
//! The parser is intentionally forgiving: malformed lines are skipped, a
//! trailing `# comment` is ignored, host names are compared case-insensitively
//! (ASCII), and aliases on the same line all match. IPv4 and IPv6 entries are
//! both accepted; the caller filters by family.
//!
//! `std`-free, unit-tested on the host (`std-port/host-tests`).

use core::net::IpAddr;

/// Maximum number of matches one lookup returns.
pub const MAX_HOSTS: usize = 8;

/// Look up `host` in an `/etc/hosts` file and append matching addresses.
///
/// Returns the number of addresses written (duplicates are elided). More than
/// `out.len()` matches are truncated.
pub fn lookup(contents: &str, host: &str, out: &mut [IpAddr]) -> usize {
    if host.is_empty() {
        return 0;
    }
    let mut written = 0usize;
    for line in contents.lines() {
        let line = line.split('#').next().unwrap_or("");
        let mut fields = line.split_whitespace();
        let Some(ip_text) = fields.next() else { continue };
        let Ok(ip) = ip_text.parse::<IpAddr>() else {
            continue;
        };
        for name in fields {
            if !name.eq_ignore_ascii_case(host) {
                continue;
            }
            if written < out.len() && !out[..written].contains(&ip) {
                out[written] = ip;
                written += 1;
            }
            break;
        }
    }
    written
}

/// The first host name of an `/etc/hostname` file (or `None`).
pub fn hostname(contents: &str) -> Option<&str> {
    contents
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .and_then(|line| line.split_whitespace().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ips(text: &str, host: &str) -> Vec<IpAddr> {
        let mut out = [IpAddr::V4(core::net::Ipv4Addr::UNSPECIFIED); MAX_HOSTS];
        let n = lookup(text, host, &mut out);
        out[..n].to_vec()
    }

    #[test]
    fn matches_names_and_aliases_case_insensitively() {
        let hosts = "\
127.0.0.1   localhost localhost.localdomain
10.0.2.15   rkos rkos.local
# 10.0.2.16 commented
::1         localhost ip6-localhost
";
        assert_eq!(
            ips(hosts, "localhost"),
            vec!["127.0.0.1".parse::<IpAddr>().unwrap(), "::1".parse().unwrap()]
        );
        assert_eq!(ips(hosts, "LOCALHOST.LOCALDOMAIN"), vec!["127.0.0.1".parse::<IpAddr>().unwrap()]);
        assert_eq!(ips(hosts, "rkos"), vec!["10.0.2.15".parse::<IpAddr>().unwrap()]);
        assert!(ips(hosts, "commented").is_empty());
        assert!(ips(hosts, "unknown").is_empty());
    }

    #[test]
    fn skips_malformed_lines_and_dedupes() {
        let hosts = "\
not-an-ip host
10.0.0.1   host
10.0.0.1   host
";
        assert_eq!(ips(hosts, "host"), vec!["10.0.0.1".parse::<IpAddr>().unwrap()]);
        assert!(ips("", "host").is_empty());
        assert!(ips("10.0.0.1 host", "").is_empty());
    }

    #[test]
    fn respects_output_capacity() {
        let mut text = String::new();
        for i in 0..20 {
            text.push_str(&format!("10.0.0.{} host\n", i + 1));
        }
        let mut out = [IpAddr::V4(core::net::Ipv4Addr::UNSPECIFIED); 3];
        assert_eq!(lookup(&text, "host", &mut out), 3);
    }

    #[test]
    fn hostname_file() {
        assert_eq!(hostname("rkos\n"), Some("rkos"));
        assert_eq!(hostname("\n# comment\nrkos-desktop extra\n"), Some("rkos-desktop"));
        assert_eq!(hostname(""), None);
    }
}
