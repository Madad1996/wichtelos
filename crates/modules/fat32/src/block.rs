//! Block-device abstraction used by the FAT32 driver.
//!
//! The VFS never talks to virtio/MMIO directly: the kernel (or a host test)
//! passes a [`BlockDevice`] into [`crate::Vfs::mount_block`]. Sectors are
//! 512 bytes; a driver may report a larger logical sector via
//! [`BlockDevice::sector_count`] only in units of 512.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::support::Errno;

/// A writable block device with 512-byte sectors.
pub trait BlockDevice {
    /// Read sector `lba` into `buf` (which is one sector, 512 bytes).
    fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Errno>;
    /// Write `buf` (one sector, 512 bytes) to sector `lba`.
    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), Errno>;
    /// Number of 512-byte sectors.
    fn sector_count(&self) -> u64;
    /// Flush the device's write cache.
    fn flush(&mut self) -> Result<(), Errno>;
}

/// In-memory block device for tests and RAM disks.
///
/// The backing buffer is shared, so a test can inspect or remount the image
/// after the VFS dropped its handle: construct with [`MemBlockDevice::handle`]
/// and pass a fresh device over the same buffer to a second mount.
#[derive(Clone)]
pub struct MemBlockDevice {
    data: Rc<RefCell<Vec<u8>>>,
}

impl MemBlockDevice {
    /// Create a zeroed device with `sectors` 512-byte sectors.
    pub fn new(sectors: u64) -> Self {
        let sectors = usize::try_from(sectors).unwrap_or(0);
        Self {
            data: Rc::new(RefCell::new(alloc::vec![0u8; sectors * 512])),
        }
    }

    /// Create a device over an existing image (length must be a multiple of
    /// 512; otherwise the trailing bytes are ignored).
    pub fn from_image(image: Vec<u8>) -> Self {
        let len = image.len() / 512 * 512;
        let mut data = image;
        data.truncate(len);
        Self {
            data: Rc::new(RefCell::new(data)),
        }
    }

    /// Shared backing buffer (for another mount or for test assertions).
    pub fn handle(&self) -> Rc<RefCell<Vec<u8>>> {
        self.data.clone()
    }

    /// Fresh device over the same backing buffer.
    pub fn reopen(&self) -> Self {
        Self {
            data: self.data.clone(),
        }
    }

    /// Number of sectors currently backing this device.
    pub fn sectors(&self) -> u64 {
        (self.data.borrow().len() / 512) as u64
    }
}

impl BlockDevice for MemBlockDevice {
    fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Errno> {
        if buf.len() != 512 {
            return Err(Errno::Inval);
        }
        let data = self.data.borrow();
        let start = usize::try_from(lba).map_err(|_| Errno::Inval)? * 512;
        let end = start.checked_add(512).ok_or(Errno::Inval)?;
        let sector = data.get(start..end).ok_or(Errno::Inval)?;
        buf.copy_from_slice(sector);
        Ok(())
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), Errno> {
        if buf.len() != 512 {
            return Err(Errno::Inval);
        }
        let mut data = self.data.borrow_mut();
        let start = usize::try_from(lba).map_err(|_| Errno::Inval)? * 512;
        let end = start.checked_add(512).ok_or(Errno::Inval)?;
        let sector = data.get_mut(start..end).ok_or(Errno::Inval)?;
        sector.copy_from_slice(buf);
        Ok(())
    }

    fn sector_count(&self) -> u64 {
        (self.data.borrow().len() / 512) as u64
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }
}
