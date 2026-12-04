//! smoltcp `phy::Device` adapter for the virtio-net driver.
//!
//! The adapter is deliberately thin: it copies one received frame into a
//! fixed-size buffer (the driver returns a borrowed slice that cannot be held
//! while the transmit token borrows the device) and turns the driver's
//! `transmit(&[u8])` into a smoltcp [`TxToken`].
//!
//! The driver API this builds on (owned by `crates/drivers/src/virtio_net.rs`):
//!
//! ```text
//! VirtioNet::init() -> Option<VirtioNet>
//! net.mac() -> [u8; 6]
//! net.receive() -> Option<&[u8]>      // full Ethernet frame, no virtio_net_hdr
//! net.transmit(&[u8])                  // full Ethernet frame
//! net.link_up() -> bool
//! ```

use smoltcp::phy::{self, ChecksumCapabilities, Device, DeviceCapabilities, Medium};
use smoltcp::time::Instant;

use rkos_drivers::virtio_net::VirtioNet;

/// Maximum Ethernet frame we accept from / hand to the driver (1500 MTU + header).
pub const MAX_FRAME: usize = 1514;

/// smoltcp device backed by the virtio-net driver.
pub struct VirtioNetDevice {
    net: VirtioNet,
    mac: [u8; 6],
    tx: [u8; MAX_FRAME],
}

impl VirtioNetDevice {
    /// Wrap an initialised driver. Returns `None` for an invalid MAC (all-zero
    /// or multicast), which smoltcp would reject when creating the interface.
    pub fn new(net: VirtioNet) -> Option<Self> {
        let mac = net.mac();
        if mac == [0; 6] || mac[0] & 1 != 0 {
            return None;
        }
        Some(Self {
            net,
            mac,
            tx: [0; MAX_FRAME],
        })
    }

    /// MAC address reported by the driver.
    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// Physical link state (virtio-net carrier).
    pub fn link_up(&mut self) -> bool {
        self.net.link_up()
    }
}

/// Received frame. Owns a copy so that the receive token does not borrow the
/// device while the transmit token does.
pub struct RxToken {
    data: [u8; MAX_FRAME],
    len: usize,
}

impl phy::RxToken for RxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.data[..self.len])
    }
}

/// Transmit token handing one frame to the driver.
pub struct TxToken<'a> {
    net: &'a mut VirtioNet,
    buffer: &'a mut [u8],
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let len = len.min(self.buffer.len());
        let result = f(&mut self.buffer[..len]);
        let _ = self.net.transmit(&self.buffer[..len]);
        result
    }
}

impl Device for VirtioNetDevice {
    type RxToken<'a>
        = RxToken
    where
        Self: 'a;
    type TxToken<'a>
        = TxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let mut data = [0u8; MAX_FRAME];
        let len = {
            let frame = self.net.receive()?;
            let len = frame.len().min(MAX_FRAME);
            data[..len].copy_from_slice(&frame[..len]);
            len
        };
        Some((
            RxToken { data, len },
            TxToken {
                net: &mut self.net,
                buffer: &mut self.tx,
            },
        ))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(TxToken {
            net: &mut self.net,
            buffer: &mut self.tx,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        // `DeviceCapabilities` is #[non_exhaustive], so no struct literal.
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1500;
        caps.max_burst_size = Some(1);
        // Checksums are computed in software: virtio-net without
        // VIRTIO_NET_F_GUEST_CSUM does not offload them.
        caps.checksum = ChecksumCapabilities::default();
        caps
    }
}
