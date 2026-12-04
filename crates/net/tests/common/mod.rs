//! Shared test support: a virtual Ethernet cable between two smoltcp devices.
//!
//! No hardware, no smoltcp `Loopback` global queue: each end has its own RX
//! queue and writes transmitted frames into the peer's RX queue. This models a
//! real point-to-point link (including ARP) and lets two `Network` instances
//! talk to each other in one process.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use smoltcp::phy::{self, ChecksumCapabilities, Device, DeviceCapabilities, Medium};
use smoltcp::time::Instant;

/// Shared frame queue (one direction of the cable).
#[derive(Clone, Default)]
pub struct Queue(Rc<RefCell<VecDeque<Vec<u8>>>>);

impl Queue {
    fn push(&self, frame: Vec<u8>) {
        self.0.borrow_mut().push_back(frame);
    }

    fn pop(&self) -> Option<Vec<u8>> {
        self.0.borrow_mut().pop_front()
    }

    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }
}

/// One end of a virtual cable.
pub struct CableEnd {
    tx: Queue,
    rx: Queue,
    mac: [u8; 6],
}

impl CableEnd {
    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn rx_len(&self) -> usize {
        self.rx.len()
    }
}

/// Create two connected endpoints: frames sent by A arrive at B and vice versa.
pub fn cable_pair() -> (CableEnd, CableEnd) {
    let a_to_b = Queue::default();
    let b_to_a = Queue::default();
    (
        CableEnd {
            tx: a_to_b.clone(),
            rx: b_to_a.clone(),
            mac: [0x02, 0x00, 0x00, 0x00, 0x00, 0x0a],
        },
        CableEnd {
            tx: b_to_a,
            rx: a_to_b,
            mac: [0x02, 0x00, 0x00, 0x00, 0x00, 0x0b],
        },
    )
}

pub struct RxToken(Vec<u8>);

impl phy::RxToken for RxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

pub struct TxToken<'a> {
    queue: &'a Queue,
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut frame = vec![0u8; len];
        let result = f(&mut frame);
        self.queue.push(frame);
        result
    }
}

impl Device for CableEnd {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let frame = self.rx.pop()?;
        Some((RxToken(frame), TxToken { queue: &self.tx }))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(TxToken { queue: &self.tx })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1500;
        caps.max_burst_size = Some(1);
        caps.checksum = ChecksumCapabilities::default();
        caps
    }
}
