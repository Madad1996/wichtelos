//! `rkos-net`: TCP/IP for rkos on top of [smoltcp].
//!
//! The crate is platform independent. It talks to a [`smoltcp::phy::Device`];
//! the concrete virtio-net adapter lives in [`device`] behind the
//! `virtio-net` feature. Host tests use smoltcp's loopback or a virtual cable,
//! so the whole stack (ICMP, TCP, UDP, DHCP, timers) can be exercised without
//! hardware.
//!
//! # Layering
//!
//! ```text
//! rkos-drivers::virtio_net  (Ethernet frames, DeviceID 1)
//!         │  phy::Device (RX/TX tokens)
//!         ▼
//! [Network]  smoltcp Interface + SocketSet + DHCP/ping bookkeeping
//!         │  TcpHandle / UdpHandle / RequestHandle
//!         ▼
//! rkos-syscalls (later: socket(2)/connect(2)/... wrappers)
//! ```
//!
//! # Address model
//!
//! `Network::over` defaults to the QEMU user-network address
//! **10.0.2.15/24**, gateway **10.0.2.2**. [`Network::set_static`] replaces it,
//! [`Network::dhcp`] additionally runs a DHCPv4 client (the static address
//! stays until a lease arrives).
//!
//! # Time
//!
//! Callers pass a monotonic millisecond counter to [`Network::poll`]. All
//! timers (TCP retransmission, DHCP retry, ping RTT) are derived from it.
//!
//! # Non-goals
//!
//! IPv6, DNS, raw sockets, async/wakers and Berkeley-socket blocking semantics
//! are intentionally absent. The API is non-blocking: `read`/`write` return 0
//! when nothing is ready, the caller polls again.
//!
//! [smoltcp]: https://github.com/smoltcp-rs/smoltcp
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{ChecksumCapabilities, Device};
use smoltcp::socket::{dhcpv4, icmp, tcp, udp};
use smoltcp::time::Instant;
// Re-export the address types so the kernel glue does not need a direct
// smoltcp dependency.
pub use smoltcp::socket::tcp::State as TcpState;
pub use smoltcp::wire::{IpAddress, IpEndpoint, Ipv4Address};
use smoltcp::wire::{
    EthernetAddress, HardwareAddress, Icmpv4Packet, Icmpv4Repr, IpCidr, Ipv4Cidr,
};

#[cfg(all(feature = "virtio-net", target_arch = "aarch64"))]
pub mod device;

#[cfg(all(feature = "virtio-net", target_arch = "aarch64"))]
pub use device::VirtioNetDevice;

/// Default address in QEMU's user-mode network (`-netdev user`).
pub const QEMU_IP: Ipv4Address = Ipv4Address::new(10, 0, 2, 15);
/// Default prefix length of the QEMU user network.
pub const QEMU_PREFIX_LEN: u8 = 24;
/// Default gateway in QEMU's user-mode network.
pub const QEMU_GATEWAY: Ipv4Address = Ipv4Address::new(10, 0, 2, 2);

/// TCP receive/send buffer per socket.
pub const TCP_BUFFER: usize = 8192;
/// UDP packet/payload buffer per socket.
pub const UDP_BUFFER: usize = 2048;
/// ICMP packet buffer per ping socket.
pub const ICMP_BUFFER: usize = 512;
/// First ephemeral local port for outgoing TCP connections.
pub const EPHEMERAL_PORT_START: u16 = 49152;

/// Errors returned by the non-blocking socket API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetError {
    /// The socket is in the wrong state for this operation.
    InvalidState,
    /// Address/port is not usable (unspecified, zero, or wrong family).
    Unaddressable,
    /// The transmit buffer is full; poll and retry.
    BufferFull,
    /// The receive buffer passed by the caller is too small.
    BufferTooSmall,
    /// No IPv4 address is configured on the interface.
    NoIp,
    /// No route to the destination.
    NoRoute,
    /// No data/connection yet; poll and retry.
    NotReady,
    /// The connection was closed/aborted.
    Closed,
}

/// Handle to a TCP socket (client connection or accepted connection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpHandle(SocketHandle);

/// Handle to a listening TCP socket. The listener owns one smoltcp socket and
/// is kept alive across `accept()` calls (see [`Network::tcp_accept`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpListener {
    handle: SocketHandle,
    port: u16,
}

impl TcpListener {
    /// Port this listener is bound to.
    pub const fn port(&self) -> u16 {
        self.port
    }
}

/// Handle to a UDP socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpHandle(SocketHandle);

/// Handle to an in-flight ping. Cheap to copy; keep it around until
/// [`Network::ping_result`] returns a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestHandle {
    id: u16,
}

/// Result of one completed ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingReply {
    /// Round-trip time in milliseconds, as measured between the `poll` call
    /// that observed the reply and the last `poll` before `ping()`.
    pub rtt_ms: u64,
    /// Sequence number echoed by the peer.
    pub seq_no: u16,
    /// Ping target.
    pub target: Ipv4Address,
}

struct PingState {
    id: u16,
    seq_no: u16,
    target: Ipv4Address,
    handle: SocketHandle,
    sent_ms: u64,
    result: Option<PingReply>,
}

/// A smoltcp network stack bound to one device.
///
/// `D` is a [`smoltcp::phy::Device`]; for the kernel this is
/// [`VirtioNetDevice`] (feature `virtio-net`), for host tests it is
/// `smoltcp::phy::Loopback` or a virtual cable end.
pub struct Network<D: Device> {
    iface: Interface,
    device: D,
    sockets: SocketSet<'static>,
    mac: [u8; 6],
    now_ms: u64,
    gateway: Option<Ipv4Address>,
    prefix_len: u8,
    /// DNS server learned from DHCP (option 6), if any.
    dns: Option<Ipv4Address>,
    /// Incremented every time a DHCP lease is applied (0 = never).
    dhcp_generation: u64,
    dhcp: Option<SocketHandle>,
    pings: Vec<PingState>,
    next_ping_id: u16,
    next_ping_seq: u16,
    next_local_port: u16,
}

impl<D: Device> Network<D> {
    /// Build a stack over any smoltcp device. `mac` must be a unicast
    /// Ethernet address; smoltcp panics on multicast/all-zero addresses, so
    /// this returns `None` instead.
    ///
    /// The interface starts with the QEMU user-network address
    /// [`QEMU_IP`]/[`QEMU_PREFIX_LEN`] and gateway [`QEMU_GATEWAY`].
    pub fn over(mut device: D, mac: [u8; 6]) -> Option<Self> {
        if mac == [0; 6] || mac[0] & 1 != 0 {
            return None;
        }
        let config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        let iface = Interface::new(config, &mut device, Instant::from_millis(0));
        let mut network = Self {
            iface,
            device,
            sockets: SocketSet::new(Vec::new()),
            mac,
            now_ms: 0,
            gateway: None,
            prefix_len: 0,
            dns: None,
            dhcp_generation: 0,
            dhcp: None,
            pings: Vec::new(),
            next_ping_id: 1,
            next_ping_seq: 0,
            next_local_port: EPHEMERAL_PORT_START,
        };
        network.set_static(QEMU_IP, QEMU_PREFIX_LEN, QEMU_GATEWAY);
        Some(network)
    }

    /// MAC address of the interface.
    pub const fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// Current IPv4 address, if configured.
    pub fn ip(&self) -> Option<Ipv4Address> {
        self.iface.ipv4_addr()
    }

    /// Current default gateway, if configured.
    pub const fn gateway(&self) -> Option<Ipv4Address> {
        self.gateway
    }

    /// Prefix length of the current IPv4 address (0 when unconfigured).
    pub const fn prefix_len(&self) -> u8 {
        self.prefix_len
    }

    /// DNS server learned from DHCP (option 6), if any.
    pub const fn dns(&self) -> Option<Ipv4Address> {
        self.dns
    }

    /// Counter incremented for every applied DHCP lease.
    pub const fn dhcp_generation(&self) -> u64 {
        self.dhcp_generation
    }

    /// Whether a DHCP client has been started.
    pub const fn dhcp_enabled(&self) -> bool {
        self.dhcp.is_some()
    }

    /// Set a static IPv4 address (and default gateway).
    pub fn set_static(&mut self, ip: Ipv4Address, prefix_len: u8, gateway: Ipv4Address) {
        self.apply_ipv4(Ipv4Cidr::new(ip, prefix_len), Some(gateway));
    }

    /// Start a DHCPv4 client. The current address stays configured until the
    /// lease arrives; [`Network::poll`] applies it automatically.
    pub fn dhcp(&mut self) {
        if self.dhcp.is_none() {
            let handle = self.sockets.add(dhcpv4::Socket::new());
            self.dhcp = Some(handle);
        }
    }

    fn apply_ipv4(&mut self, address: Ipv4Cidr, router: Option<Ipv4Address>) {
        self.prefix_len = address.prefix_len();
        self.iface.update_ip_addrs(|addrs| {
            addrs.clear();
            let _ = addrs.push(IpCidr::Ipv4(address));
        });
        if let Some(router) = router {
            let _ = self.iface.routes_mut().add_default_ipv4_route(router);
            self.gateway = Some(router);
        }
    }

    /// Drive the stack: receive/transmit frames, advance TCP timers, apply
    /// DHCP leases and collect ping replies. `now_ms` must be monotonic.
    pub fn poll(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
        let now = Instant::from_millis(now_ms.min(i64::MAX as u64) as i64);
        let _ = self.iface.poll(now, &mut self.device, &mut self.sockets);
        self.process_dhcp();
        self.process_pings();
    }

    /// Milliseconds until the stack wants to be polled again, if any socket
    /// has a timer (retransmission, DHCP retry, ...).
    pub fn poll_delay_ms(&mut self, now_ms: u64) -> Option<u64> {
        let now = Instant::from_millis(now_ms.min(i64::MAX as u64) as i64);
        self.iface.poll_delay(now, &self.sockets).map(|d| d.total_millis())
    }

    fn process_dhcp(&mut self) {
        let Some(handle) = self.dhcp else {
            return;
        };
        let mut update = None;
        {
            let socket = self.sockets.get_mut::<dhcpv4::Socket>(handle);
            if let Some(dhcpv4::Event::Configured(config)) = socket.poll() {
                update = Some((
                    config.address,
                    config.router,
                    config.dns_servers.first().copied(),
                ));
            }
        }
        if let Some((address, router, dns)) = update {
            if dns.is_some() {
                self.dns = dns;
            }
            self.apply_ipv4(address, router);
            self.dhcp_generation = self.dhcp_generation.wrapping_add(1);
        }
    }

    // -----------------------------------------------------------------
    // ICMP ping
    // -----------------------------------------------------------------

    /// Send one ICMP echo request. Keep the returned handle and poll the
    /// network; [`Network::ping_result`] then reports the RTT.
    ///
    /// Returns `None` if the target is unspecified or the ICMP buffer is full.
    pub fn ping(&mut self, target: Ipv4Address) -> Option<RequestHandle> {
        if target.is_unspecified() {
            return None;
        }
        let id = self.next_ping_id;
        self.next_ping_id = self.next_ping_id.wrapping_add(1).max(1);
        let seq_no = self.next_ping_seq;
        self.next_ping_seq = self.next_ping_seq.wrapping_add(1);

        let mut socket = icmp::Socket::new(icmp_buffer(), icmp_buffer());
        socket.bind(icmp::Endpoint::Ident(id)).ok()?;
        let handle = self.sockets.add(socket);

        let repr = Icmpv4Repr::EchoRequest {
            ident: id,
            seq_no,
            data: PING_DATA,
        };
        {
            let socket = self.sockets.get_mut::<icmp::Socket>(handle);
            let buffer = socket
                .send(repr.buffer_len(), IpAddress::Ipv4(target))
                .ok()?;
            let mut packet = Icmpv4Packet::new_unchecked(buffer);
            repr.emit(&mut packet, &ChecksumCapabilities::default());
        }
        self.pings.push(PingState {
            id,
            seq_no,
            target,
            handle,
            sent_ms: self.now_ms,
            result: None,
        });
        Some(RequestHandle { id })
    }

    /// Completed reply for a ping, if it has arrived.
    pub fn ping_result(&self, request: RequestHandle) -> Option<PingReply> {
        self.pings
            .iter()
            .find(|state| state.id == request.id)
            .and_then(|state| state.result)
    }

    fn process_pings(&mut self) {
        for index in 0..self.pings.len() {
            if self.pings[index].result.is_some() {
                continue;
            }
            let handle = self.pings[index].handle;
            let id = self.pings[index].id;
            let mut reply = None;
            loop {
                let parsed = {
                    let socket = self.sockets.get_mut::<icmp::Socket>(handle);
                    match socket.recv() {
                        Ok((buffer, _source)) => parse_icmp(buffer),
                        Err(_) => break,
                    }
                };
                if let Some(ParsedIcmp::EchoReply { ident, seq_no }) = parsed {
                    if ident == id && seq_no == self.pings[index].seq_no {
                        let rtt_ms = self.now_ms.saturating_sub(self.pings[index].sent_ms);
                        reply = Some(PingReply {
                            rtt_ms,
                            seq_no,
                            target: self.pings[index].target,
                        });
                        break;
                    }
                }
            }
            if let Some(reply) = reply {
                self.pings[index].result = Some(reply);
            }
        }
    }

    // -----------------------------------------------------------------
    // TCP
    // -----------------------------------------------------------------

    /// Start listening on `port` (all local addresses).
    pub fn tcp_listen(&mut self, port: u16) -> Option<TcpListener> {
        if port == 0 {
            return None;
        }
        let mut socket = tcp_socket();
        socket.listen(port).ok()?;
        Some(TcpListener {
            handle: self.sockets.add(socket),
            port,
        })
    }

    /// Accept one connection on a listener, if the TCP handshake completed.
    ///
    /// smoltcp has no separate accept queue: the listening socket becomes the
    /// connection. To keep accepting, this method installs a fresh listening
    /// socket on the same port and advances `listener` to it. The returned
    /// handle is the accepted connection.
    pub fn tcp_accept(&mut self, listener: &mut TcpListener) -> Option<TcpHandle> {
        let state = self
            .sockets
            .get::<tcp::Socket>(listener.handle)
            .state();
        // Return only fully established connections: the kernel glue can read
        // immediately without handling SYN-RECEIVED.
        if !matches!(
            state,
            tcp::State::Established | tcp::State::CloseWait | tcp::State::LastAck
        ) {
            return None;
        }
        let connection = listener.handle;
        let mut next = tcp_socket();
        if next.listen(listener.port).is_ok() {
            listener.handle = self.sockets.add(next);
        }
        Some(TcpHandle(connection))
    }

    /// Open a TCP connection to `ip:port`.
    pub fn tcp_connect(&mut self, ip: Ipv4Address, port: u16) -> Option<TcpHandle> {
        if port == 0 || ip.is_unspecified() {
            return None;
        }
        let local_port = self.next_local_port();
        let mut socket = tcp_socket();
        socket
            .connect(
                self.iface.context(),
                IpEndpoint::new(IpAddress::Ipv4(ip), port),
                local_port,
            )
            .ok()?;
        Some(TcpHandle(self.sockets.add(socket)))
    }

    /// Current TCP state.
    pub fn tcp_state(&self, handle: TcpHandle) -> tcp::State {
        self.sockets.get::<tcp::Socket>(handle.0).state()
    }

    /// Whether the connection is established.
    pub fn tcp_connected(&self, handle: TcpHandle) -> bool {
        self.tcp_state(handle) == tcp::State::Established
    }

    /// Bytes waiting in the receive buffer.
    pub fn tcp_pending(&self, handle: TcpHandle) -> usize {
        self.sockets.get::<tcp::Socket>(handle.0).recv_queue()
    }

    /// Read up to `buf.len()` bytes. Returns `Ok(0)` when nothing is queued.
    pub fn tcp_read(&mut self, handle: TcpHandle, buf: &mut [u8]) -> Result<usize, NetError> {
        let socket = self.sockets.get_mut::<tcp::Socket>(handle.0);
        match socket.recv_slice(buf) {
            // smoltcp 0.14 reports an empty queue as Ok(0); only state errors
            // are Err.
            Ok(n) => Ok(n),
            Err(tcp::RecvError::InvalidState) => Err(NetError::NotReady),
            Err(tcp::RecvError::Finished) => Err(NetError::Closed),
        }
    }

    /// Queue bytes for transmission. Returns `Ok(0)` if the send buffer is
    /// full (poll first, then retry).
    pub fn tcp_write(&mut self, handle: TcpHandle, data: &[u8]) -> Result<usize, NetError> {
        let socket = self.sockets.get_mut::<tcp::Socket>(handle.0);
        match socket.send_slice(data) {
            // Full send buffer is Ok(0) in smoltcp 0.14.
            Ok(n) => Ok(n),
            Err(tcp::SendError::InvalidState) => Err(NetError::InvalidState),
        }
    }

    /// Graceful close: send FIN once the queued data is transmitted.
    pub fn tcp_close(&mut self, handle: TcpHandle) {
        self.sockets.get_mut::<tcp::Socket>(handle.0).close();
    }

    /// Abortive close (RST).
    pub fn tcp_abort(&mut self, handle: TcpHandle) {
        self.sockets.get_mut::<tcp::Socket>(handle.0).abort();
    }

    /// Remote endpoint of a connection, once known.
    pub fn tcp_remote(&self, handle: TcpHandle) -> Option<IpEndpoint> {
        self.sockets.get::<tcp::Socket>(handle.0).remote_endpoint()
    }

    fn next_local_port(&mut self) -> u16 {
        let port = self.next_local_port;
        self.next_local_port = if port >= u16::MAX {
            EPHEMERAL_PORT_START
        } else {
            port + 1
        };
        port
    }

    // -----------------------------------------------------------------
    // UDP
    // -----------------------------------------------------------------

    /// Bind a UDP socket to `port`.
    pub fn udp_bind(&mut self, port: u16) -> Option<UdpHandle> {
        if port == 0 {
            return None;
        }
        let mut socket = udp::Socket::new(udp_buffer(), udp_buffer());
        socket.bind(port).ok()?;
        Some(UdpHandle(self.sockets.add(socket)))
    }

    /// Send a UDP datagram.
    pub fn udp_send(
        &mut self,
        handle: UdpHandle,
        ip: Ipv4Address,
        port: u16,
        data: &[u8],
    ) -> Result<(), NetError> {
        if port == 0 || ip.is_unspecified() {
            return Err(NetError::Unaddressable);
        }
        let socket = self.sockets.get_mut::<udp::Socket>(handle.0);
        match socket.send_slice(data, IpEndpoint::new(IpAddress::Ipv4(ip), port)) {
            Ok(()) => Ok(()),
            Err(udp::SendError::BufferFull) => Err(NetError::BufferFull),
            Err(udp::SendError::Unaddressable) => Err(NetError::Unaddressable),
        }
    }

    /// Receive one datagram. `Ok(None)` means the receive queue is empty.
    pub fn udp_recv(
        &mut self,
        handle: UdpHandle,
        buf: &mut [u8],
    ) -> Result<Option<(usize, IpEndpoint)>, NetError> {
        let socket = self.sockets.get_mut::<udp::Socket>(handle.0);
        match socket.recv_slice(buf) {
            Ok((n, metadata)) => Ok(Some((n, metadata.endpoint))),
            Err(udp::RecvError::Exhausted) => Ok(None),
            Err(udp::RecvError::Truncated) => Err(NetError::BufferTooSmall),
        }
    }

    /// Close a UDP socket.
    pub fn udp_close(&mut self, handle: UdpHandle) {
        self.sockets.get_mut::<udp::Socket>(handle.0).close();
    }
}

#[cfg(all(feature = "virtio-net", target_arch = "aarch64"))]
impl Network<VirtioNetDevice> {
    /// Build a stack over the virtio-net driver.
    pub fn new(virtio: rkos_drivers::virtio_net::VirtioNet) -> Option<Self> {
        let device = VirtioNetDevice::new(virtio)?;
        let mac = device.mac();
        Self::over(device, mac)
    }
}

const PING_DATA: &[u8] = b"rkos-net ping";

enum ParsedIcmp {
    EchoReply { ident: u16, seq_no: u16 },
    Other,
}

fn parse_icmp(buffer: &[u8]) -> Option<ParsedIcmp> {
    let packet = Icmpv4Packet::new_checked(buffer).ok()?;
    let repr = Icmpv4Repr::parse(&packet, &ChecksumCapabilities::ignored()).ok()?;
    match repr {
        Icmpv4Repr::EchoReply { ident, seq_no, .. } => Some(ParsedIcmp::EchoReply { ident, seq_no }),
        _ => Some(ParsedIcmp::Other),
    }
}

fn tcp_socket() -> tcp::Socket<'static> {
    tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
        tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
    )
}

fn udp_buffer() -> udp::PacketBuffer<'static> {
    udp::PacketBuffer::new(
        vec![udp::PacketMetadata::EMPTY; 8],
        vec![0; UDP_BUFFER],
    )
}

fn icmp_buffer() -> icmp::PacketBuffer<'static> {
    icmp::PacketBuffer::new(
        vec![icmp::PacketMetadata::EMPTY; 4],
        vec![0; ICMP_BUFFER],
    )
}

