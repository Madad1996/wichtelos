//! virtio-blk block device driver (DeviceID 2).
//!
//! Uses the shared [`super::virtio_mmio`] transport (legacy v1 and modern v2)
//! with the request queue (queue 0). A request is a three-descriptor chain:
//!
//! ```text
//! [0] request header (16 B, device reads)  type u32 | reserved u32 | sector u64
//! [1] data buffer     (512 B * n)          read: device writes, write: device reads
//! [2] status byte     (1 B, device writes) 0 = OK, 1 = IOERR, 2 = UNSUPP
//! ```
//!
//! A flush request has no data descriptor (header + status only). Requests are
//! synchronous: the driver posts the chain, polls the used ring with a timer
//! deadline (`rkos_arch::timer`) and then reads the status byte. The transport
//! cleans descriptors/buffers before the doorbell and invalidates them before
//! the completion is read, so the driver never touches stale cache lines.
//!
//! # Capacity / features
//!
//! `capacity` is read from the device config space (512-byte sectors). If the
//! device advertises `VIRTIO_BLK_F_RO`, reads work and writes/flush return
//! [`BlkError::ReadOnly`].
//!
//! # API / VFS adapter
//!
//! `rkos-vfs` will define its own `BlockDevice` trait with [`Errno`]. Until
//! that trait exists this module exposes inherent methods plus the local
//! [`BlockDevice`] mirror:
//!
//! ```text
//! fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError>
//! fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), BlkError>
//! fn flush(&mut self) -> Result<(), BlkError>
//! fn capacity_sectors(&self) -> u64
//! ```
//!
//! The VFS adapter only has to map [`BlkError`] to `Errno` (suggested:
//! `OutOfRange -> Inval`, `ReadOnly -> Perm`/`Rofs`, `Timeout`/`Io` -> `Io`,
//! `Unsupported -> Notsup`, `NoDevice -> NoDev`).
use super::virtio_mmio::{self, VirtioMmio};

/// Virtio device id of a block device.
pub const DEVICE_ID_BLOCK: u32 = 2;

/// Sector size expected by virtio-blk (bytes).
pub const SECTOR_SIZE: usize = 512;

/// `VIRTIO_BLK_F_RO`: the device is read-only.
pub const VIRTIO_BLK_F_RO: u64 = 1 << 5;

// Request types from the virtio specification.
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;

// Status values written by the device.
const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;

/// Upper bound for one synchronous request (ms). A 512-byte request completes
/// in microseconds; the generous value only covers a fully loaded TCG host.
const REQUEST_TIMEOUT_MS: u64 = 5_000;

/// Fallback poll budget when the generic timer is not programmed.
const TIMEOUT_SPINS: u64 = 200_000_000;

/// Errors returned by the block driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlkError {
    /// No virtio-blk device was found (or its transport setup failed).
    NoDevice,
    /// The device is read-only (`VIRTIO_BLK_F_RO`).
    ReadOnly,
    /// The buffer is smaller than one 512-byte sector.
    BufferTooSmall,
    /// The buffer length is not a multiple of 512 or does not fit `u32`.
    InvalidLength,
    /// The requested LBA range is outside `capacity`.
    OutOfRange,
    /// The virtqueue has no free descriptor triple.
    QueueFull,
    /// The device did not complete the request before the deadline.
    Timeout,
    /// A previous timeout left the queue in an unknown state.
    DeviceFailed,
    /// The device reported `IOERR`.
    Io,
    /// The device reported that the request type is unsupported.
    Unsupported,
    /// Any other non-zero status byte written by the device.
    Status(u8),
}

/// Driver-side mirror of the future `rkos-vfs::BlockDevice` trait.
///
/// The VFS trait will use `Errno`; this local trait keeps the driver free of a
/// `rkos-vfs` dependency until that crate exposes it. An adapter can implement
/// the VFS trait by forwarding to these methods and mapping [`BlkError`].
pub trait BlockDevice {
    /// Read one or more 512-byte sectors starting at `lba` into `buf`.
    fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError>;
    /// Write one or more 512-byte sectors from `buf` starting at `lba`.
    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), BlkError>;
    /// Flush the device write cache.
    fn flush(&mut self) -> Result<(), BlkError>;
    /// Device capacity in 512-byte sectors.
    fn capacity_sectors(&self) -> u64;
    /// `true` when the device is read-only.
    fn read_only(&self) -> bool;
}

/// The 16-byte virtio-blk request header.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RequestHeader {
    req_type: u32,
    reserved: u32,
    sector: u64,
}

/// virtio-blk device instance.
pub struct VirtioBlk {
    device: VirtioMmio,
    capacity: u64,
    read_only: bool,
    header: RequestHeader,
    status: u8,
    requests: u64,
    failed: bool,
}

impl VirtioBlk {
    /// Find the first virtio-blk device and read its capacity/features.
    ///
    /// Returns `None` when no block device is present or the transport cannot
    /// be set up. Multiple block devices are not distinguished yet: the first
    /// matching virtio-mmio slot wins.
    pub fn init() -> Option<Self> {
        let device = VirtioMmio::find(DEVICE_ID_BLOCK)?;
        let features = device.device_features();
        let read_only = features & VIRTIO_BLK_F_RO != 0;
        let capacity = device.config_u64(0)?;
        if capacity == 0 {
            rkos_log::logln!("virtio-blk: capacity is 0, ignoring device");
            return None;
        }
        let mib = capacity.saturating_mul(SECTOR_SIZE as u64) / (1024 * 1024);
        rkos_log::logln!(
            "virtio-blk: {} Sektoren ({} MiB), {} ({} mmio @ {:#x})",
            capacity,
            mib,
            if read_only { "read-only" } else { "read/write" },
            if device.is_legacy() {
                "legacy v1"
            } else {
                "modern v2"
            },
            device.base()
        );
        Some(Self {
            device,
            capacity,
            read_only,
            header: RequestHeader::default(),
            status: 0xff,
            requests: 0,
            failed: false,
        })
    }

    /// Device capacity in 512-byte sectors.
    pub fn capacity_sectors(&self) -> u64 {
        self.capacity
    }

    /// Device capacity in bytes (saturating).
    pub fn size_bytes(&self) -> u64 {
        self.capacity.saturating_mul(SECTOR_SIZE as u64)
    }

    /// `true` when `VIRTIO_BLK_F_RO` was negotiated.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Number of successfully completed requests (diagnostics).
    pub fn requests(&self) -> u64 {
        self.requests
    }

    /// Read sectors starting at `lba` into `buf`.
    ///
    /// `buf.len()` must be a positive multiple of [`SECTOR_SIZE`] and the
    /// range must fit into the device capacity.
    pub fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError> {
        if buf.len() < SECTOR_SIZE {
            return Err(BlkError::BufferTooSmall);
        }
        let len = u32::try_from(buf.len()).map_err(|_| BlkError::InvalidLength)?;
        self.submit(VIRTIO_BLK_T_IN, lba, buf.as_mut_ptr() as u64, len, true)
    }

    /// Write sectors from `buf` starting at `lba`.
    ///
    /// `buf.len()` must be a positive multiple of [`SECTOR_SIZE`] and the
    /// range must fit into the device capacity.
    pub fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), BlkError> {
        if buf.len() < SECTOR_SIZE {
            return Err(BlkError::BufferTooSmall);
        }
        if self.read_only {
            return Err(BlkError::ReadOnly);
        }
        let len = u32::try_from(buf.len()).map_err(|_| BlkError::InvalidLength)?;
        self.submit(VIRTIO_BLK_T_OUT, lba, buf.as_ptr() as u64, len, false)
    }

    /// Flush the device write cache (`VIRTIO_BLK_T_FLUSH`).
    pub fn flush(&mut self) -> Result<(), BlkError> {
        if self.read_only {
            return Err(BlkError::ReadOnly);
        }
        self.submit_flush()
    }

    /// Submit a data request (read or write) with the 3-descriptor chain.
    fn submit(
        &mut self,
        req_type: u32,
        lba: u64,
        data_addr: u64,
        data_len: u32,
        device_writes: bool,
    ) -> Result<(), BlkError> {
        if self.failed {
            return Err(BlkError::DeviceFailed);
        }
        if data_len == 0 || data_len as usize % SECTOR_SIZE != 0 {
            return Err(BlkError::InvalidLength);
        }
        let sectors = (data_len as u64) / SECTOR_SIZE as u64;
        match lba.checked_add(sectors) {
            Some(end) if end <= self.capacity => {}
            _ => return Err(BlkError::OutOfRange),
        }

        self.header = RequestHeader {
            req_type,
            reserved: 0,
            sector: lba,
        };
        self.status = 0xff;

        let header_addr = core::ptr::addr_of!(self.header) as u64;
        let status_addr = core::ptr::addr_of!(self.status) as u64;
        let head = self
            .device
            .queue_add_chain(&[
                (
                    header_addr,
                    core::mem::size_of::<RequestHeader>() as u32,
                    false,
                ),
                (data_addr, data_len, device_writes),
                (status_addr, 1, true),
            ])
            .ok_or(BlkError::QueueFull)?;

        self.finish(head)
    }

    /// Submit a flush request (header + status, no data descriptor).
    fn submit_flush(&mut self) -> Result<(), BlkError> {
        if self.failed {
            return Err(BlkError::DeviceFailed);
        }
        self.header = RequestHeader {
            req_type: VIRTIO_BLK_T_FLUSH,
            reserved: 0,
            sector: 0,
        };
        self.status = 0xff;

        let header_addr = core::ptr::addr_of!(self.header) as u64;
        let status_addr = core::ptr::addr_of!(self.status) as u64;
        let head = self
            .device
            .queue_add_chain(&[
                (
                    header_addr,
                    core::mem::size_of::<RequestHeader>() as u32,
                    false,
                ),
                (status_addr, 1, true),
            ])
            .ok_or(BlkError::QueueFull)?;
        self.finish(head)
    }

    /// Wait for `head` to appear in the used ring and evaluate the status byte.
    fn finish(&mut self, head: u16) -> Result<(), BlkError> {
        let has_timer = rkos_arch::timer::freq_hz() != 0;
        let deadline = rkos_arch::timer::now_ms().saturating_add(REQUEST_TIMEOUT_MS);
        let mut spins: u64 = 0;

        loop {
            if let Some((id, _used_len)) = self.device.queue_used_pop_chain() {
                if id == head {
                    break;
                }
                // A stale completion (only possible after an earlier timeout):
                // keep draining. `failed` prevents posting new requests after
                // a timeout, so this is a safety net only.
                continue;
            }
            if has_timer {
                if rkos_arch::timer::now_ms() >= deadline {
                    self.failed = true;
                    rkos_log::logln!("virtio-blk: request timeout (head {})", head);
                    return Err(BlkError::Timeout);
                }
            } else if spins >= TIMEOUT_SPINS {
                self.failed = true;
                rkos_log::logln!("virtio-blk: request timeout (no timer, head {})", head);
                return Err(BlkError::Timeout);
            }
            spins = spins.wrapping_add(1);
            core::hint::spin_loop();
        }

        self.requests = self.requests.wrapping_add(1);
        match self.status {
            VIRTIO_BLK_S_OK => Ok(()),
            VIRTIO_BLK_S_IOERR => Err(BlkError::Io),
            VIRTIO_BLK_S_UNSUPP => Err(BlkError::Unsupported),
            other => Err(BlkError::Status(other)),
        }
    }
}

impl BlockDevice for VirtioBlk {
    fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError> {
        VirtioBlk::read_sector(self, lba, buf)
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), BlkError> {
        VirtioBlk::write_sector(self, lba, buf)
    }

    fn flush(&mut self) -> Result<(), BlkError> {
        VirtioBlk::flush(self)
    }

    fn capacity_sectors(&self) -> u64 {
        self.capacity
    }

    fn read_only(&self) -> bool {
        self.read_only
    }
}

/// Kernel bring-up self-test (feature `blk-selftest`).
///
/// Reads sector 0 and checks the FAT32 boot signature (`0x55AA` at 510/511 and
/// `"FAT32"` in the BPB), writes a pattern to sector 100, flushes, reads it
/// back and compares. The exact summary line is
/// `virtio-blk: <n> Sektoren (<m> MiB), lese/schreibe OK`.
///
/// This writes to the disk, so it is only compiled into the dedicated
/// `blk-selftest` kernel used by `scripts/blk-test.sh` and must never be
/// enabled for the ESP/browser image.
pub fn selftest() {
    let Some(mut blk) = VirtioBlk::init() else {
        rkos_log::logln!("virtio-blk: kein Blockgeraet gefunden");
        return;
    };
    let capacity = blk.capacity_sectors();
    let mib = capacity.saturating_mul(SECTOR_SIZE as u64) / (1024 * 1024);
    let mut ok = true;

    let mut sector0 = [0u8; SECTOR_SIZE];
    match blk.read_sector(0, &mut sector0) {
        Ok(()) => {
            let fat = sector0[510] == 0x55 && sector0[511] == 0xaa && &sector0[82..87] == b"FAT32";
            rkos_log::logln!(
                "virtio-blk: Sektor 0 FAT32-Signatur {}",
                if fat { "OK" } else { "FEHLT" }
            );
            ok &= fat;
        }
        Err(error) => {
            rkos_log::logln!("virtio-blk: Sektor 0 lesen fehlgeschlagen: {:?}", error);
            ok = false;
        }
    }

    let mut write_buf = [0u8; SECTOR_SIZE];
    for (index, byte) in write_buf.iter_mut().enumerate() {
        *byte = (index as u8) ^ 0x5a;
    }
    let mut roundtrip = false;
    let mut flush_ok = false;
    match blk.write_sector(100, &write_buf) {
        Ok(()) => match blk.flush() {
            Ok(()) => flush_ok = true,
            Err(error) => rkos_log::logln!("virtio-blk: flush fehlgeschlagen: {:?}", error),
        },
        Err(error) => rkos_log::logln!(
            "virtio-blk: Sektor 100 schreiben fehlgeschlagen: {:?}",
            error
        ),
    }
    if flush_ok {
        let mut read_buf = [0u8; SECTOR_SIZE];
        match blk.read_sector(100, &mut read_buf) {
            Ok(()) => roundtrip = read_buf == write_buf,
            Err(error) => {
                rkos_log::logln!("virtio-blk: Sektor 100 lesen fehlgeschlagen: {:?}", error)
            }
        }
    }
    rkos_log::logln!(
        "virtio-blk: Sektor 100 Schreib-/Lese-Roundtrip {}",
        if roundtrip { "OK" } else { "FEHLER" }
    );
    ok &= roundtrip;

    rkos_log::logln!(
        "virtio-blk: {} Sektoren ({} MiB), lese/schreibe {}",
        capacity,
        mib,
        if ok { "OK" } else { "FEHLER" }
    );
}

/// Re-export of the transport base for diagnostics.
pub use virtio_mmio::MMIO_BASE as VIRTIO_MMIO_BASE;
