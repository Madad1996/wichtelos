//! `rkos-pci` - minimal PCIe ECAM enumeration for the rkos kernel.
//!
//! QEMU `virt` exposes the PCIe host bridge's ECAM at [`ECAM_BASE`] and its
//! 64-bit MMIO window at [`PCIE_MMIO_BASE`]. The kernel MMU maps 2 MiB at both
//! addresses (Device-nGnRnE), so this crate deliberately scans only the first
//! two buses (`MAX_BUS = 2`); scanning bus 2..255 would touch unmapped Device
//! addresses and fault on real hardware/HVF.
//!
//! The crate is allocation-only (`alloc::Vec`) and free of UI/theme types; it
//! builds on the host for the pure BAR/class tests.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use core::ptr;

/// PCIe ECAM base on QEMU `virt` (QEMU >= 5, 256 GiB window).
pub const ECAM_BASE: u64 = 0x4010_0000_00;
/// Legacy PCIe ECAM base (older QEMU / some boards).
pub const ECAM_BASE_LEGACY: u64 = 0x3F00_0000;
/// ECAM bases probed in order (high first; the legacy base is the fallback).
pub const ECAM_BASES: [u64; 2] = [ECAM_BASE, ECAM_BASE_LEGACY];
/// Base of the 2 MiB PCIe MMIO window the kernel maps for device BARs.
pub const PCIE_MMIO_BASE: u64 = 0x1000_0000;
/// End (exclusive) of the mapped PCIe MMIO window.
pub const PCIE_MMIO_END: u64 = PCIE_MMIO_BASE + 0x20_0000;
/// Number of ECAM buses covered by the 2 MiB kernel mapping.
pub const MAX_BUS: u8 = 2;

/// One decoded PCI BAR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bar {
    /// MMIO address (or I/O port address when `is_mmio` is false).
    pub address: u64,
    /// Size in bytes when known (0 = not sized yet).
    pub size: u64,
    /// Memory BAR (false for I/O BARs).
    pub is_mmio: bool,
    /// 64-bit memory BAR.
    pub is_64bit: bool,
    /// Prefetchable memory BAR.
    pub prefetchable: bool,
    /// BAR index (0..5).
    pub index: u8,
}

impl Bar {
    /// `true` when this BAR can hold an MMIO register window.
    pub fn is_mmio(&self) -> bool {
        self.is_mmio
    }
}

/// One PCI function found on the ECAM bus.
#[derive(Clone, Copy, Debug)]
pub struct PciDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub device_id: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub header_type: u8,
    pub bars: [Bar; 6],
    pub irq_line: u8,
    pub irq_pin: u8,
    /// ECAM base this function was read from.
    pub ecam_base: u64,
}

impl PciDevice {
    /// `true` for an xHCI controller (class 0C/03/30, QEMU Red Hat or NEC).
    pub fn is_xhci(&self) -> bool {
        is_xhci_ids(self.vendor, self.device_id)
            || (self.class == 0x0c && self.subclass == 0x03 && self.prog_if == 0x30)
    }

    /// `true` for the QEMU `qemu-xhci` device (1b36:000d).
    pub fn is_qemu_xhci(&self) -> bool {
        self.vendor == 0x1b36 && self.device_id == 0x000d
    }

    /// Human-readable controller name.
    pub fn xhci_name(&self) -> &'static str {
        if self.is_qemu_xhci() {
            "qemu-xhci"
        } else if self.vendor == 0x1033 {
            "nec-xhci"
        } else {
            "xhci"
        }
    }

    /// Location string `bb:dd.f`.
    pub fn location(&self) -> (u8, u8, u8) {
        (self.bus, self.device, self.function)
    }

    /// Enable memory space decoding (command register bit 1).
    pub fn enable_memory(&mut self) {
        let command = self.config_read16(0x04);
        self.config_write16(0x04, command | (1 << 1));
    }

    /// Enable bus-master/DMA (command register bit 2).
    pub fn enable_bus_master(&mut self) {
        let command = self.config_read16(0x04);
        self.config_write16(0x04, command | (1 << 2));
    }

    /// Size a memory BAR with the standard all-ones probe and restore it.
    pub fn size_mmio_bar(&mut self, index: usize) -> u64 {
        if index >= self.bars.len() || !self.bars[index].is_mmio {
            return 0;
        }
        let is_64bit = self.bars[index].is_64bit;
        let low_offset = (0x10 + index * 4) as u8;
        let saved_low = self.config_read32(low_offset);
        let saved_high = if is_64bit {
            self.config_read32(low_offset + 4)
        } else {
            0
        };

        self.config_write32(low_offset, 0xffff_ffff);
        if is_64bit {
            self.config_write32(low_offset + 4, 0xffff_ffff);
        }
        let mask_low = self.config_read32(low_offset);
        let mask_high = if is_64bit {
            self.config_read32(low_offset + 4)
        } else {
            0
        };

        // Restore the original address before assigning anything.
        self.config_write32(low_offset, saved_low);
        if is_64bit {
            self.config_write32(low_offset + 4, saved_high);
        }

        let mask = if is_64bit {
            ((mask_high as u64) << 32) | (mask_low as u64 & !0xf)
        } else {
            mask_low as u64 & !0xf
        };
        let size = bar_size_from_mask(mask);
        self.bars[index].size = size;
        size
    }

    /// Program a 64-bit/32-bit memory BAR to `address` (must be aligned).
    pub fn assign_mmio_bar(&mut self, index: usize, address: u64) -> bool {
        if index >= self.bars.len() || !self.bars[index].is_mmio {
            return false;
        }
        let is_64bit = self.bars[index].is_64bit;
        let size = self.bars[index].size;
        if address & (size.max(0x10) - 1) != 0 {
            return false;
        }
        let low_offset = (0x10 + index * 4) as u8;
        self.config_write32(low_offset, address as u32);
        if is_64bit {
            self.config_write32(low_offset + 4, (address >> 32) as u32);
        }
        self.bars[index].address = address;
        true
    }

    fn config_address(&self, offset: u8) -> usize {
        self.ecam_base as usize
            + ((self.bus as usize) << 20)
            + ((self.device as usize) << 15)
            + ((self.function as usize) << 12)
            + offset as usize
    }

    pub fn config_read32(&self, offset: u8) -> u32 {
        // SAFETY: the ECAM window is identity mapped as Device memory.
        unsafe {
            ptr::read_volatile(self.config_address(offset & !3u8) as *const u32)
        }
    }

    pub fn config_read16(&self, offset: u8) -> u16 {
        // SAFETY: ECAM supports 16-bit config reads.
        unsafe {
            ptr::read_volatile(self.config_address(offset & !1u8) as *const u16)
        }
    }

    pub fn config_read8(&self, offset: u8) -> u8 {
        // SAFETY: ECAM supports 8-bit config reads.
        unsafe { ptr::read_volatile(self.config_address(offset) as *const u8) }
    }

    pub fn config_write32(&self, offset: u8, value: u32) {
        // SAFETY: ECAM supports 32-bit config writes.
        unsafe {
            ptr::write_volatile(self.config_address(offset & !3u8) as *mut u32, value)
        }
    }

    pub fn config_write16(&self, offset: u8, value: u16) {
        // SAFETY: ECAM supports 16-bit config writes.
        unsafe {
            ptr::write_volatile(self.config_address(offset & !1u8) as *mut u16, value)
        }
    }
}

/// Scan the mapped ECAM buses and return every present PCI function.
///
/// QEMU >= 5 places the ECAM at 0x4010_0000_00; older boards use 0x3F00_0000.
/// Both windows are mapped by the kernel MMU; the first non-empty scan wins.
pub fn scan() -> Vec<PciDevice> {
    for ecam_base in ECAM_BASES {
        let devices = scan_at(ecam_base);
        if !devices.is_empty() {
            return devices;
        }
    }
    Vec::new()
}

/// Scan one ECAM base.
pub fn scan_at(ecam_base: u64) -> Vec<PciDevice> {
    let mut devices = Vec::new();
    for bus in 0..MAX_BUS {
        for device in 0..32u8 {
            for function in 0..8u8 {
                let base = ecam_base as usize
                    + ((bus as usize) << 20)
                    + ((device as usize) << 15)
                    + ((function as usize) << 12);
                // SAFETY: the ECAM window is identity mapped as Device memory.
                let vendor = unsafe { ptr::read_volatile(base as *const u16) };
                if vendor == 0xffff {
                    if function == 0 {
                        break;
                    }
                    continue;
                }
                // SAFETY: same ECAM window.
                let header_type = unsafe { ptr::read_volatile((base + 0x0e) as *const u8) };
                let config = |offset: u8| -> u32 {
                    // SAFETY: ECAM window, aligned offset.
                    unsafe { ptr::read_volatile((base + (offset as usize & 0xffc)) as *const u32) }
                };
                let value = config(0x00);
                let vendor = value as u16;
                let device_id = (value >> 16) as u16;
                let class_value = config(0x08);
                let bars = decode_bars(&config);
                let mut pci = PciDevice {
                    bus,
                    device,
                    function,
                    vendor,
                    device_id,
                    class: ((class_value >> 24) & 0xff) as u8,
                    subclass: ((class_value >> 16) & 0xff) as u8,
                    prog_if: ((class_value >> 8) & 0xff) as u8,
                    header_type,
                    bars,
                    irq_line: 0,
                    irq_pin: 0,
                    ecam_base,
                };
                pci.irq_line = pci.config_read8(0x3c);
                pci.irq_pin = pci.config_read8(0x3d);
                devices.push(pci);
                if function == 0 && header_type & 0x80 == 0 {
                    break;
                }
            }
        }
    }
    devices
}

/// Decode BAR0..5 into [`Bar`] values (addresses only; sizes default to 0).
pub fn decode_bars(config: &dyn Fn(u8) -> u32) -> [Bar; 6] {
    let mut bars = [Bar::default(); 6];
    let mut index = 0usize;
    while index < 6 {
        let low = config(0x10 + (index as u8) * 4);
        if low == 0 {
            bars[index] = Bar {
                index: index as u8,
                ..Bar::default()
            };
            index += 1;
            continue;
        }
        if low & 1 != 0 {
            // I/O BAR.
            bars[index] = Bar {
                address: (low & !0x3) as u64,
                size: 0,
                is_mmio: false,
                is_64bit: false,
                prefetchable: false,
                index: index as u8,
            };
            index += 1;
            continue;
        }
        let kind = (low >> 1) & 0x3;
        let is_64bit = kind == 0x2;
        let prefetchable = kind == 0x1;
        let mut address = (low & !0xf) as u64;
        if is_64bit && index + 1 < 6 {
            let high = config(0x10 + ((index + 1) as u8) * 4);
            address |= (high as u64) << 32;
        }
        bars[index] = Bar {
            address,
            size: 0,
            is_mmio: true,
            is_64bit,
            prefetchable,
            index: index as u8,
        };
        if is_64bit && index + 1 < 6 {
            bars[index + 1] = Bar {
                index: (index + 1) as u8,
                ..Bar::default()
            };
            index += 2;
        } else {
            index += 1;
        }
    }
    bars
}

/// `true` for known xHCI vendor/device IDs (QEMU Red Hat, NEC).
pub fn is_xhci_ids(vendor: u16, device: u16) -> bool {
    (vendor == 0x1b36 && device == 0x000d) || vendor == 0x1033
}

/// Size represented by an all-ones BAR mask (`0` mask = 0).
pub fn bar_size_from_mask(mask: u64) -> u64 {
    if mask == 0 {
        return 0;
    }
    if mask <= u32::MAX as u64 {
        // 32-bit BAR: invert within 32 bits (the high half is not part of the
        // size mask).
        (!(mask as u32)).wrapping_add(1) as u64
    } else {
        (!mask).wrapping_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_size_masks() {
        assert_eq!(bar_size_from_mask(0xffff_0000), 0x1_0000);
        assert_eq!(bar_size_from_mask(0xffff_ffff), 0x1);
        assert_eq!(bar_size_from_mask(0), 0);
    }

    #[test]
    fn xhci_ids_and_classes() {
        assert!(is_xhci_ids(0x1b36, 0x000d));
        assert!(is_xhci_ids(0x1033, 0x1234));
        assert!(!is_xhci_ids(0x1af4, 0x1000));
        let dev = PciDevice {
            bus: 0,
            device: 2,
            function: 0,
            vendor: 0x1b36,
            device_id: 0x000d,
            class: 0x0c,
            subclass: 0x03,
            prog_if: 0x30,
            header_type: 0,
            bars: [Bar::default(); 6],
            irq_line: 0,
            irq_pin: 0,
            ecam_base: 0,
        };
        assert!(dev.is_xhci());
        assert_eq!(dev.xhci_name(), "qemu-xhci");
    }

    #[test]
    fn decode_32bit_and_64bit_bars() {
        // BAR0: 32-bit MMIO at 0x1000_0000, BAR1: 64-bit MMIO at 0x2000_0000.
        let values = [
            (0usize, 0x1000_0000u32),
            (1, 0x2000_0004),
            (2, 0x0000_0000),
        ];
        let config = |offset: u8| -> u32 {
            let index = ((offset as usize) - 0x10) / 4;
            values.get(index).map(|(_, value)| *value).unwrap_or(0)
        };
        let bars = decode_bars(&config);
        assert!(bars[0].is_mmio);
        assert!(!bars[0].is_64bit);
        assert_eq!(bars[0].address, 0x1000_0000);
        assert!(bars[1].is_mmio);
        assert!(bars[1].is_64bit);
        assert_eq!(bars[1].address, 0x2000_0000);
    }
}
