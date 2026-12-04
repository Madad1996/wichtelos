//! Kernel network bring-up: virtio-net + the `rkos-net` (smoltcp) stack.
//!
//! One stack instance lives in a process-global cell: the scheduler polls it
//! next to `wake_expired`, the `ping` syscall uses it, and the VFS forwards
//! AF_INET descriptors to [`KernelNetSockets`]. The kernel is single-threaded
//! (secondary CPUs are parked at the entry), so the global accessors are safe
//! as long as callers do not re-enter a network call from inside one.

use core::cell::UnsafeCell;

use rkos_linux_abi::traits::NetSockets;
use rkos_linux_abi::Errno;
use rkos_net::{Ipv4Address, Network, TcpHandle, VirtioNetDevice};

struct NetCell(UnsafeCell<Option<KernelNet>>);

// SAFETY: single-core kernel; no IRQ handler touches the network stack.
unsafe impl Sync for NetCell {}

static NET: NetCell = NetCell(UnsafeCell::new(None));

/// Zero-sized handle the VFS stores in AF_INET descriptors.
pub struct KernelNetSockets;

/// The descriptor backend installed in the VFS at boot.
pub static KERNEL_NET_SOCKETS: KernelNetSockets = KernelNetSockets;

enum NetSocket {
    Tcp(TcpHandle),
}

/// One network stack instance owned by the kernel.
struct KernelNet {
    stack: Network<VirtioNetDevice>,
    sockets: alloc::vec::Vec<Option<NetSocket>>,
    logged_dhcp: u64,
}

impl KernelNet {
    fn init() -> Option<Self> {
        // SAFETY: boot-time, single-threaded, no other virtio-net user.
        let virtio = unsafe { crate::drivers::virtio_net::VirtioNet::init() }?;
        let mac = virtio.mac();
        if !virtio.link_up() {
            rkos_log::logln!("net: virtio-net link down");
            return None;
        }
        rkos_log::logln!(
            "net: virtio-net mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link true",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        );
        let mut stack = Network::new(virtio)?;
        stack.set_static(
            Ipv4Address::new(10, 0, 2, 15),
            24,
            Ipv4Address::new(10, 0, 2, 2),
        );
        stack.dhcp();
        Some(Self {
            stack,
            sockets: alloc::vec::Vec::new(),
            logged_dhcp: 0,
        })
    }

    fn poll(&mut self, now_ms: u64) {
        self.stack.poll(now_ms);
        let generation = self.stack.dhcp_generation();
        if generation == 0 || generation == self.logged_dhcp {
            return;
        }
        self.logged_dhcp = generation;
        let Some(ip) = self.stack.ip() else {
            return;
        };
        let prefix = self.stack.prefix_len();
        match self.stack.gateway() {
            Some(gateway) => rkos_log::logln!(
                "net: dhcp {}.{}.{}.{}/{} gw {}.{}.{}.{}",
                ip.octets()[0],
                ip.octets()[1],
                ip.octets()[2],
                ip.octets()[3],
                prefix,
                gateway.octets()[0],
                gateway.octets()[1],
                gateway.octets()[2],
                gateway.octets()[3]
            ),
            None => rkos_log::logln!(
                "net: dhcp {}.{}.{}.{}/{} (kein Gateway)",
                ip.octets()[0],
                ip.octets()[1],
                ip.octets()[2],
                ip.octets()[3],
                prefix
            ),
        }
        if let Some(dns) = self.stack.dns() {
            rkos_log::logln!(
                "net: dhcp dns {}.{}.{}.{}",
                dns.octets()[0],
                dns.octets()[1],
                dns.octets()[2],
                dns.octets()[3]
            );
        }
    }

    fn ping(&mut self, target: Ipv4Address, timeout_ms: u64) -> Option<u64> {
        let request = self.stack.ping(target)?;
        let deadline = crate::timer::now_ms().saturating_add(timeout_ms);
        loop {
            let now = crate::timer::now_ms();
            self.stack.poll(now);
            if let Some(reply) = self.stack.ping_result(request) {
                return Some(reply.rtt_ms);
            }
            if now >= deadline {
                return None;
            }
            crate::timer::sleep_ms(1);
        }
    }
}

fn with_net<R>(f: impl FnOnce(&mut KernelNet) -> R) -> Option<R> {
    // SAFETY: single-core kernel, see the module comment.
    let slot = unsafe { &mut *NET.0.get() };
    slot.as_mut().map(f)
}

/// Initialise virtio-net + the stack. Silent when the machine has no NIC.
pub fn init() {
    // SAFETY: called once during boot, before any other network user.
    let slot = unsafe { &mut *NET.0.get() };
    *slot = KernelNet::init();
}

/// Drive RX/TX and DHCP from the scheduler loop.
pub fn poll(now_ms: u64) {
    let _ = with_net(|net| net.poll(now_ms));
}

/// ICMP echo; blocks (polling) up to `timeout_ms`.
pub fn ping(target: Ipv4Address, timeout_ms: u64) -> Option<u64> {
    with_net(|net| net.ping(target, timeout_ms)).flatten()
}

fn map_net_error(error: rkos_net::NetError) -> Errno {
    match error {
        rkos_net::NetError::NotReady | rkos_net::NetError::BufferFull => Errno::Again,
        rkos_net::NetError::Closed => Errno::ConnReset,
        rkos_net::NetError::NoRoute | rkos_net::NetError::NoIp => Errno::NetUnreach,
        rkos_net::NetError::BufferTooSmall => Errno::MsgSize,
        rkos_net::NetError::Unaddressable => Errno::AddrNotAvail,
        _ => Errno::Io,
    }
}

impl KernelNetSockets {
    fn create(&self, type_: i32, protocol: i32) -> Result<u64, Errno> {
        const SOCK_STREAM: i32 = 1;
        const SOCK_DGRAM: i32 = 2;
        if protocol != 0 {
            return Err(Errno::ProtoNoSupport);
        }
        if type_ == SOCK_DGRAM {
            // UDP is not wired into the VFS yet; DNS will land with it.
            return Err(Errno::NotSupp);
        }
        if type_ != SOCK_STREAM {
            return Err(Errno::NotSupp);
        }
        with_net(|net| {
            net.sockets.push(None);
            Ok(net.sockets.len() as u64)
        })
        .unwrap_or(Err(Errno::NoDev))
    }

    fn with_socket<R>(
        &self,
        id: u64,
        f: impl FnOnce(&mut Network<VirtioNetDevice>, &mut NetSocket) -> R,
    ) -> Result<R, Errno> {
        with_net(|net| {
            let index = usize::try_from(id).ok().and_then(|i| i.checked_sub(1));
            let slots = &mut net.sockets;
            let slot = index
                .and_then(|index| slots.get_mut(index))
                .and_then(|slot| slot.as_mut())
                .ok_or(Errno::BadF)?;
            Ok(f(&mut net.stack, slot))
        })
        .unwrap_or(Err(Errno::NoDev))
    }
}

impl NetSockets for KernelNetSockets {
    fn socket(&self, type_: i32, protocol: i32) -> Result<u64, Errno> {
        self.create(type_, protocol)
    }

    fn connect(&self, id: u64, addr: [u8; 4], port: u16) -> Result<(), Errno> {
        let target = Ipv4Address::new(addr[0], addr[1], addr[2], addr[3]);
        with_net(|net| {
            let handle = net
                .stack
                .tcp_connect(target, port)
                .ok_or(Errno::NoSys)?;
            let slot = usize::try_from(id)
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|index| net.sockets.get_mut(index))
                .ok_or(Errno::BadF)?;
            *slot = Some(NetSocket::Tcp(handle));
            let deadline = crate::timer::now_ms().saturating_add(5_000);
            loop {
                let now = crate::timer::now_ms();
                net.stack.poll(now);
                if net.stack.tcp_connected(handle) {
                    return Ok(());
                }
                if now >= deadline {
                    net.stack.tcp_abort(handle);
                    return Err(Errno::Timer);
                }
                crate::timer::sleep_ms(1);
            }
        })
        .unwrap_or(Err(Errno::NoDev))
    }

    fn send(&self, id: u64, data: &[u8]) -> Result<usize, Errno> {
        self.with_socket(id, |stack, socket| {
            if let NetSocket::Tcp(handle) = socket {
                stack.poll(crate::timer::now_ms());
                match stack.tcp_write(*handle, data) {
                    Ok(count) => return Ok(count),
                    Err(error) => return Err(map_net_error(error)),
                }
            }
            Err(Errno::BadF)
        })?
    }

    fn recv(&self, id: u64, out: &mut [u8]) -> Result<usize, Errno> {
        self.with_socket(id, |stack, socket| {
            if let NetSocket::Tcp(handle) = socket {
                stack.poll(crate::timer::now_ms());
                return match stack.tcp_read(*handle, out) {
                    Ok(count) if count > 0 => Ok(count),
                    Ok(_) => {
                        if stack.tcp_connected(*handle) {
                            Err(Errno::Again)
                        } else {
                            Ok(0)
                        }
                    }
                    Err(error) => Err(map_net_error(error)),
                };
            }
            Err(Errno::BadF)
        })?
    }

    fn close(&self, id: u64) {
        let _ = with_net(|net| {
            let index = usize::try_from(id).ok().and_then(|i| i.checked_sub(1));
            let Some(slot) = index.and_then(|index| net.sockets.get_mut(index)) else {
                return;
            };
            if let Some(NetSocket::Tcp(handle)) = slot.take() {
                net.stack.tcp_abort(handle);
            }
        });
    }

    fn shutdown(&self, id: u64, _how: i32) -> Result<(), Errno> {
        self.with_socket(id, |stack, socket| {
            if let NetSocket::Tcp(handle) = socket {
                stack.tcp_abort(*handle);
            }
        })?;
        Ok(())
    }

    fn poll(&self, id: u64, events: u16) -> u16 {
        const POLLIN: u16 = 0x1;
        const POLLOUT: u16 = 0x4;
        let result = self.with_socket(id, |stack, socket| {
            if let NetSocket::Tcp(handle) = socket {
                stack.poll(crate::timer::now_ms());
                let mut revents = 0u16;
                if events & POLLIN != 0 {
                    let pending = stack.tcp_pending(*handle);
                    if pending > 0 || !stack.tcp_connected(*handle) {
                        revents |= POLLIN;
                    }
                }
                if events & POLLOUT != 0 && stack.tcp_connected(*handle) {
                    revents |= POLLOUT;
                }
                return revents;
            }
            0
        });
        result.unwrap_or(0)
    }
}
