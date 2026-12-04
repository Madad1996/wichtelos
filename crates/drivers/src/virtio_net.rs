//! virtio-net network device driver (DeviceID 1).
//!
//! Hardware side only: this driver moves raw Ethernet frames between the
//! virtqueue and the caller. There is deliberately **no** network stack,
//! ARP cache or IP logic here - `crates/net` (smoltcp) builds on
//! [`VirtioNet::receive`] and [`VirtioNet::transmit`].
//!
//! # Queues and headers
//!
//! virtio-net uses two virtqueues: **RX (0)** and **TX (1)**. Both are
//! configured by the shared [`super::virtio_mmio`] transport in one
//! `DRIVER_OK` sequence. Every buffer starts with a `virtio_net_hdr`:
//!
//! * legacy transport: 10 bytes (`flags`, `gso_type`, `hdr_len`, `gso_size`,
//!   `csum_start`, `csum_offset`),
//! * modern transport: 12 bytes (plus `num_buffers`).
//!
//! The driver never negotiates GSO/checksum offloads, so transmitted headers
//! are all zero and received frames whose header carries offload flags are
//! dropped (the stack would have to reassemble them). [`VirtioNet::receive`]
//! returns the payload **without** the header.
//!
//! # RX ownership
//!
//! All [`RX_BUFFERS`] buffers are posted at init. A consumed buffer is
//! re-posted on the **next** `receive` call: the returned frame slice points
//! into driver-owned memory that the device must not touch until then, which
//! is exactly the lifetime of the borrow (`&mut self`). This keeps `receive`
//! allocation-free and non-blocking.
//!
//! # TX ownership
//!
//! TX frames are copied into a small pool of static buffers and posted
//! asynchronously. Completions are reaped at the start of every `transmit`
//! (and counted by [`VirtioNet::tx_pending`]); when all [`TX_BUFFERS`] slots
//! are in flight, `transmit` returns [`NetError::TxFull`] instead of blocking.
//!
//! # Features and config space
//!
//! `VIRTIO_NET_F_MAC` (5) is requested so the 6-byte MAC at config offset 0 is
//! valid; `VIRTIO_NET_F_STATUS` (16) lets [`VirtioNet::link_up`] read the
//! device status at config offset 6. Both are negotiated as an offered subset
//! by [`VirtioMmio::find_with_queues_and_features`].
use core::ptr;

use super::virtio_mmio::{self, VirtioMmio};

/// Virtio device id of a network device.
pub const DEVICE_ID_NET: u32 = 1;

/// `VIRTIO_NET_F_MAC`: a MAC address is available in config space.
pub const VIRTIO_NET_F_MAC: u64 = 1 << 5;
/// `VIRTIO_NET_F_STATUS`: config space carries the link status word.
pub const VIRTIO_NET_F_STATUS: u64 = 1 << 16;

/// virtio-net RX virtqueue.
pub const QUEUE_RX: u16 = 0;
/// virtio-net TX virtqueue.
pub const QUEUE_TX: u16 = 1;

/// Size of `virtio_net_hdr` on a legacy (version 1) transport.
pub const NET_HDR_LEGACY: usize = 10;
/// Size of `virtio_net_hdr` on a modern (version 1 feature) transport.
pub const NET_HDR_MODERN: usize = 12;

/// Maximum Ethernet frame length without FCS (1500 MTU + 14 byte header).
pub const MAX_FRAME: usize = 1514;

/// RX/TX buffer size: header + full frame with headroom.
const BUF_SIZE: usize = 2048;
/// Number of pre-posted RX buffers.
const RX_BUFFERS: usize = 8;
/// Number of in-flight TX buffers.
const TX_BUFFERS: usize = 8;

/// `VIRTIO_NET_S_LINK_UP` in the config status word.
const VIRTIO_NET_S_LINK_UP: u16 = 1;

// Supported RX header flag bits are all zero (no GSO/checksum offload).

/// Errors returned by the network driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetError {
    /// The link is down (only detectable when `VIRTIO_NET_F_STATUS` is set).
    LinkDown,
    /// The frame is empty or longer than [`MAX_FRAME`].
    FrameTooLarge,
    /// All [`TX_BUFFERS`] slots are still owned by the device.
    TxFull,
    /// The TX virtqueue has no free descriptor.
    QueueUnavailable,
}

/// Borrowed Ethernet frame without the `virtio_net_hdr`.
pub struct FrameBuf<'a> {
    /// Ethernet frame bytes (destination MAC first).
    pub data: &'a [u8],
}

/// One cache-line aligned DMA buffer. Alignment keeps cache maintenance from
/// touching a neighbouring buffer.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct NetBuf {
    bytes: [u8; BUF_SIZE],
}

static mut RX_BUFS: [NetBuf; RX_BUFFERS] = [NetBuf {
    bytes: [0; BUF_SIZE],
}; RX_BUFFERS];
static mut TX_BUFS: [NetBuf; TX_BUFFERS] = [NetBuf {
    bytes: [0; BUF_SIZE],
}; TX_BUFFERS];

fn rx_addr(slot: usize) -> u64 {
    // SAFETY: `slot < RX_BUFFERS` is guaranteed by the callers.
    unsafe { ptr::addr_of_mut!(RX_BUFS[slot].bytes) as u64 }
}

fn tx_addr(slot: usize) -> u64 {
    // SAFETY: `slot < TX_BUFFERS` is guaranteed by the callers.
    unsafe { ptr::addr_of_mut!(TX_BUFS[slot].bytes) as u64 }
}

/// virtio-net device with RX and TX virtqueues.
pub struct VirtioNet {
    device: VirtioMmio,
    mac: [u8; 6],
    hdr_len: usize,
    link_up: bool,
    /// Descriptor id posted for each RX buffer (`u16::MAX` = not posted).
    rx_posted: [u16; RX_BUFFERS],
    /// RX slot whose frame was handed out and must be re-posted next call.
    rx_hold: Option<usize>,
    /// Descriptor id of each in-flight TX buffer (`u16::MAX` = free).
    tx_posted: [u16; TX_BUFFERS],
    tx_inflight: u32,
    rx_frames: u32,
    tx_frames: u32,
}

impl VirtioNet {
    /// Find and initialize the virtio-net device.
    ///
    /// Brings up both queues in one `DRIVER_OK` sequence, reads the MAC from
    /// config space and posts all RX buffers. Returns `None` when no device is
    /// present or the transport cannot be set up.
    ///
    /// # Safety
    ///
    /// Performs MMIO on the virtio-mmio window and writes the driver's static
    /// DMA buffers; the kernel is single-threaded and calls this once.
    pub unsafe fn init() -> Option<Self> {
        let device = VirtioMmio::find_with_queues_and_features(
            DEVICE_ID_NET,
            &[QUEUE_RX, QUEUE_TX],
            VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS,
        )?;
        if !device.queue_ready(QUEUE_RX) || !device.queue_ready(QUEUE_TX) {
            rkos_log::logln!("virtio-net: RX/TX queue setup failed");
            return None;
        }

        let features = device.negotiated_features();
        let hdr_len = if device.is_legacy() {
            NET_HDR_LEGACY
        } else {
            NET_HDR_MODERN
        };
        let mac = read_mac(&device);
        if mac == [0u8; 6] {
            rkos_log::logln!("virtio-net: config space has no MAC address");
            return None;
        }
        let link_up = if features & VIRTIO_NET_F_STATUS != 0 {
            device
                .config_u16(6)
                .map(|status| status & VIRTIO_NET_S_LINK_UP != 0)
                .unwrap_or(true)
        } else {
            true
        };

        let mut net = Self {
            device,
            mac,
            hdr_len,
            link_up,
            rx_posted: [u16::MAX; RX_BUFFERS],
            rx_hold: None,
            tx_posted: [u16::MAX; TX_BUFFERS],
            tx_inflight: 0,
            rx_frames: 0,
            tx_frames: 0,
        };

        for slot in 0..RX_BUFFERS {
            if net.post_rx(slot).is_none() {
                rkos_log::logln!("virtio-net: could not post all RX buffers");
                return None;
            }
        }

        rkos_log::logln!(
            "virtio-net: {} mmio @ {:#x}, hdr {} B, queues RX/TX {}, features {:#x}",
            if net.device.is_legacy() {
                "legacy v1"
            } else {
                "modern v2"
            },
            net.device.base(),
            hdr_len,
            net.device.queue_size_of(QUEUE_RX),
            features
        );
        Some(net)
    }

    /// MAC address from config space (offset 0, 6 bytes).
    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// `true` when the device reports the link up.
    pub fn link_up(&self) -> bool {
        self.link_up
    }

    /// Receive one Ethernet frame, or `None` when the RX queue is empty.
    ///
    /// The returned slice excludes the `virtio_net_hdr` and stays valid until
    /// the next call to `receive` (the buffer is re-posted then). Frames with
    /// offload flags or truncated headers are dropped and their buffers
    /// re-posted immediately.
    pub fn receive(&mut self) -> Option<&[u8]> {
        // The device may only reuse the previously returned buffer after it
        // has been re-posted; do that before touching the used ring again.
        if let Some(slot) = self.rx_hold.take() {
            if self.post_rx(slot).is_none() {
                self.rx_hold = Some(slot);
                return None;
            }
        }

        let mut budget = RX_BUFFERS * 2;
        while budget > 0 {
            budget -= 1;
            let Some((id, used_len)) = self.device.queue_used_pop_on(QUEUE_RX) else {
                break;
            };
            let Some(slot) = self.take_posted_rx(id) else {
                continue;
            };

            let len = used_len as usize;
            if len <= self.hdr_len || len > BUF_SIZE {
                // Empty/truncated frame: recycle the buffer immediately.
                let _ = self.post_rx(slot);
                continue;
            }
            // SAFETY: the device wrote this buffer and the transport
            // invalidated its cache lines before returning it.
            let header_ok = unsafe {
                let bytes = &(*ptr::addr_of!(RX_BUFS[slot])).bytes;
                bytes[0] == 0 && bytes[1] == 0
            };
            if !header_ok {
                // GSO/checksum offload flags: no stack support, drop it.
                let _ = self.post_rx(slot);
                continue;
            }

            self.rx_frames = self.rx_frames.wrapping_add(1);
            self.rx_hold = Some(slot);
            let start = self.hdr_len;
            // SAFETY: `start < len <= BUF_SIZE`; the buffer stays posted-out
            // until the next `receive`, so the slice cannot be overwritten.
            let frame = unsafe {
                let bytes = &(*ptr::addr_of!(RX_BUFS[slot])).bytes;
                &bytes[start..len]
            };
            return Some(frame);
        }
        None
    }

    /// Transmit one Ethernet frame (without `virtio_net_hdr`).
    ///
    /// The driver prepends a zeroed header and copies the frame into its TX
    /// pool, so `frame` may be reused by the caller immediately. Completions
    /// are reaped on every call; when the pool is exhausted the call returns
    /// [`NetError::TxFull`] and the caller should retry later.
    pub fn transmit(&mut self, frame: &[u8]) -> Result<(), NetError> {
        if !self.link_up {
            return Err(NetError::LinkDown);
        }
        if frame.is_empty() || frame.len() > MAX_FRAME {
            return Err(NetError::FrameTooLarge);
        }
        self.reap_tx();
        let Some(slot) = self
            .tx_posted
            .iter()
            .position(|&id| id == u16::MAX)
        else {
            return Err(NetError::TxFull);
        };

        let total = self.hdr_len + frame.len();
        // SAFETY: `slot < TX_BUFFERS`; the buffer is only handed to the device
        // after this copy, and `total <= BUF_SIZE`.
        unsafe {
            let buf = &mut (*ptr::addr_of_mut!(TX_BUFS[slot])).bytes;
            buf[..self.hdr_len].fill(0);
            buf[self.hdr_len..total].copy_from_slice(frame);
        }

        let Some(id) = self
            .device
            .queue_add_buffer_on(QUEUE_TX, tx_addr(slot), total as u32, false)
        else {
            return Err(NetError::QueueUnavailable);
        };
        self.tx_posted[slot] = id;
        self.tx_inflight = self.tx_inflight.saturating_add(1);
        self.tx_frames = self.tx_frames.wrapping_add(1);
        Ok(())
    }

    /// Reap completed TX buffers without sending a frame.
    ///
    /// `transmit` does this implicitly before every frame; a stack that only
    /// receives (or is idle) can call this to release TX buffers and keep
    /// [`VirtioNet::tx_pending`] accurate.
    pub fn poll_tx(&mut self) {
        self.reap_tx();
    }

    /// Number of TX buffers still owned by the device.
    pub fn tx_pending(&self) -> u32 {
        self.tx_inflight
    }

    /// Total number of frames received (including dropped ones is not counted).
    pub fn rx_frames(&self) -> u32 {
        self.rx_frames
    }

    /// Total number of frames handed to the device.
    pub fn tx_frames(&self) -> u32 {
        self.tx_frames
    }

    fn post_rx(&mut self, slot: usize) -> Option<u16> {
        let id = self.device.queue_add_buffer_on(
            QUEUE_RX,
            rx_addr(slot),
            BUF_SIZE as u32,
            true,
        )?;
        self.rx_posted[slot] = id;
        Some(id)
    }

    fn take_posted_rx(&mut self, id: u16) -> Option<usize> {
        for (slot, posted) in self.rx_posted.iter_mut().enumerate() {
            if *posted == id {
                *posted = u16::MAX;
                return Some(slot);
            }
        }
        None
    }

    fn reap_tx(&mut self) {
        let mut budget = TX_BUFFERS * 2;
        while budget > 0 {
            budget -= 1;
            let Some((id, _)) = self.device.queue_used_pop_on(QUEUE_TX) else {
                break;
            };
            if let Some(slot) = self.tx_posted.iter().position(|&posted| posted == id) {
                self.tx_posted[slot] = u16::MAX;
                self.tx_inflight = self.tx_inflight.saturating_sub(1);
            }
        }
    }
}

/// Read the 6-byte MAC from config space offset 0.
fn read_mac(device: &VirtioMmio) -> [u8; 6] {
    let low = device.config_u32(0).unwrap_or(0).to_le_bytes();
    let high = device.config_u32(4).unwrap_or(0).to_le_bytes();
    [low[0], low[1], low[2], low[3], high[0], high[1]]
}

/// virtio-net bring-up self-test (`--features net-selftest`).
///
/// Sends an ARP request for 10.0.2.2 (QEMU user-mode gateway) and waits up to
/// two seconds for the reply. The final log line is the one `scripts/
/// net-selftest.sh` greps for.
#[cfg(feature = "net-selftest")]
pub fn selftest() {
    // SAFETY: boot-time self-test, single-threaded, no other net user.
    let Some(mut net) = (unsafe { VirtioNet::init() }) else {
        rkos_log::logln!("virtio-net: kein Gerät gefunden (net-selftest)");
        return;
    };

    let mac = net.mac();
    rkos_log::logln!(
        "virtio-net: mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        net.link_up()
    );
    if !net.link_up() {
        rkos_log::logln!("virtio-net: Link ist down, ARP-Test uebersprungen");
        return;
    }

    // ARP request: who has 10.0.2.2? Tell 10.0.2.15 (QEMU user-net guest).
    let mut frame = [0u8; 42];
    frame[0..6].copy_from_slice(&[0xff; 6]); // broadcast
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&[0x08, 0x06]); // ARP
    frame[14..16].copy_from_slice(&[0x00, 0x01]); // htype Ethernet
    frame[16..18].copy_from_slice(&[0x08, 0x00]); // ptype IPv4
    frame[18] = 6; // hlen
    frame[19] = 4; // plen
    frame[20..22].copy_from_slice(&[0x00, 0x01]); // request
    frame[22..28].copy_from_slice(&mac); // sender MAC
    frame[28..32].copy_from_slice(&[10, 0, 2, 15]); // sender IP
    // target MAC stays zero
    frame[38..42].copy_from_slice(&[10, 0, 2, 2]); // target IP

    match net.transmit(&frame) {
        Ok(()) => rkos_log::logln!("virtio-net: ARP request an 10.0.2.2 gesendet"),
        Err(_) => {
            rkos_log::logln!("virtio-net: ARP request konnte nicht gesendet werden");
            return;
        }
    }

    let deadline = rkos_arch::timer::now_ms().saturating_add(2000);
    let mut tx_done = false;
    let mut rx_debug = 0u32;
    while rkos_arch::timer::now_ms() < deadline {
        if !tx_done {
            net.poll_tx();
            if net.tx_pending() == 0 {
                tx_done = true;
                rkos_log::logln!("virtio-net: TX abgeschlossen");
            }
        }
        if let Some(frame) = net.receive() {
            if is_arp_reply_from(frame, [10, 0, 2, 2]) {
                rkos_log::logln!(
                    "virtio-net: mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, ARP reply von 10.0.2.2",
                    mac[0],
                    mac[1],
                    mac[2],
                    mac[3],
                    mac[4],
                    mac[5]
                );
                return;
            }
            if rx_debug < 4 {
                rx_debug += 1;
                let ethertype = if frame.len() >= 14 {
                    u16::from_be_bytes([frame[12], frame[13]])
                } else {
                    0
                };
                rkos_log::logln!(
                    "virtio-net: RX frame len={} ethertype={:#06x} (kein ARP reply)",
                    frame.len(),
                    ethertype
                );
            }
        }
        core::hint::spin_loop();
    }
    rkos_log::logln!(
        "virtio-net: kein ARP reply von 10.0.2.2 (Timeout 2 s, rx={} tx_pending={})",
        net.rx_frames(),
        net.tx_pending()
    );
}

/// `true` for an ARP reply whose sender protocol address is `ip`.
#[cfg(feature = "net-selftest")]
fn is_arp_reply_from(frame: &[u8], ip: [u8; 4]) -> bool {
    if frame.len() < 42 {
        return false;
    }
    if frame[12..14] != [0x08, 0x06] {
        return false;
    }
    if frame[14..16] != [0x00, 0x01] || frame[16..18] != [0x08, 0x00] {
        return false;
    }
    if frame[20..22] != [0x00, 0x02] {
        return false;
    }
    frame[28..32] == ip
}

/// Convenience re-export for drivers that only need the transport base.
pub use virtio_mmio::MMIO_BASE as VIRTIO_MMIO_BASE;
