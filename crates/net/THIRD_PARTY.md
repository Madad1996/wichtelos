# Third-party code: smoltcp

`rkos-net` uses **smoltcp 0.14.0** as its TCP/IP stack.

| | |
|---|---|
| Crate | `smoltcp` |
| Version | `0.14.0` (exact pin, `=0.14.0`) |
| License | **0BSD** (SPDX: `0BSD`, OSI-approved, permissive) |
| Source | https://crates.io/crates/smoltcp/0.14.0 |
| Repository | https://github.com/smoltcp-rs/smoltcp |
| Rust version | 1.91+ (rkos builds with 1.100) |

> Note: the task brief mentioned "MIT/Apache-2.0", but the actual `smoltcp`
> 0.14.0 manifest declares `license = "0BSD"`. 0BSD is a permissive,
> attribution-free license; it is compatible with the rkos code base.

## Features used (all `no_std`-compatible)

`default-features = false` is mandatory: smoltcp's default feature set enables
`std`, `log`, raw sockets and TUN/TAP, none of which exist on AArch64 bare
metal. We enable:

| Feature | Why |
|---|---|
| `alloc` | `Vec`-backed socket buffers, `SocketSet`, `phy::Loopback` |
| `medium-ethernet` | virtio-net delivers Ethernet frames (no virtio_net_hdr) |
| `proto-ipv4` | IPv4 only; IPv6 stays off (saves code/RAM) |
| `proto-dhcpv4` | DHCPv4 client protocol |
| `socket-tcp` | `tcp::Socket` |
| `socket-udp` | `udp::Socket` |
| `socket-icmp` | `icmp::Socket` for `ping()` |
| `socket-dhcpv4` | `dhcpv4::Socket` |
| `auto-icmp-echo-reply` | the interface answers ICMP echo requests itself; needed for the local loopback ping test |

Features we deliberately do **not** enable: `std`, `log`, `defmt`,
`medium-ip`, `medium-ieee802154`, `proto-ipv6`, `proto-ipv6-slaac`,
`proto-dns`, fragmentation, raw sockets, async, multicast.

## Local modifications

None. The crate is used unmodified from crates.io; `Cargo.lock` pins the
transitive dependencies (`managed`, `byteorder`, `heapless`, `bitflags`,
`cfg-if`, `HASH`).
