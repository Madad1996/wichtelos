//! PCIe/xHCI bring-up (stage 1).
//!
//! Stage 1 only enumerates PCIe via ECAM, finds the xHCI controller, assigns
//! its MMIO BAR when firmware has not done so (direct `-kernel` boot), enables
//! memory/bus-master decoding and reads the xHCI capability registers. Device
//! and HID enumeration are stage 2/3.
use core::ptr;

use rkos_pci::{PCIE_MMIO_BASE, PCIE_MMIO_END};

use crate::kprintln;

#[inline]
unsafe fn read32(address: usize, offset: usize) -> u32 {
    // SAFETY: see `read8`.
    unsafe { ptr::read_volatile((address + offset) as *const u32) }
}

/// Enumerate PCIe and bring up the xHCI controller far enough to log its
/// capabilities. Called from `kernel_main` under the `usb-selftest` feature.
pub fn probe() {
    let devices = rkos_pci::scan();
    kprintln!(
        "pci: {} Geraete auf ECAM {:#x} (Busse 0..{})",
        devices.len(),
        rkos_pci::ECAM_BASE,
        rkos_pci::MAX_BUS
    );

    let Some(mut xhci) = devices.iter().find(|device| device.is_xhci()).copied() else {
        kprintln!("usb: kein xHCI-Controller gefunden");
        return;
    };

    if !xhci.bars[0].is_mmio {
        kprintln!("usb: xHCI BAR0 ist kein MMIO-BAR");
        return;
    }

    // Firmware (UEFI) normally assigns BARs; a direct `-kernel` boot leaves
    // them unassigned. Program BAR0 into the kernel-mapped PCIe MMIO window
    // when needed.
    let mut address = xhci.bars[0].address;
    if address == 0 || address < PCIE_MMIO_BASE || address + 0x1000 > PCIE_MMIO_END {
        let size = xhci.size_mmio_bar(0);
        if size == 0 || size > (PCIE_MMIO_END - PCIE_MMIO_BASE) {
            kprintln!(
                "usb: xHCI BAR0 Groesse {:#x} passt nicht ins MMIO-Fenster",
                size
            );
            return;
        }
        if !xhci.assign_mmio_bar(0, PCIE_MMIO_BASE) {
            kprintln!(
                "usb: xHCI BAR0 konnte nicht auf {:#x} gelegt werden",
                PCIE_MMIO_BASE
            );
            return;
        }
        address = PCIE_MMIO_BASE;
        kprintln!(
            "pci: xHCI BAR0 unassigned, size={:#x} -> {:#x}",
            size,
            address
        );
    }
    xhci.enable_memory();
    xhci.enable_bus_master();

    let (bus, device, function) = xhci.location();
    let bar0 = xhci.bars[0].address;
    kprintln!(
        "pci: {} {:02x}:{:02x}.{} bar0={:#x} irq={}",
        xhci.xhci_name(),
        bus,
        device,
        function,
        bar0,
        xhci.irq_line
    );

    // Capability registers (xHCI 1.1, section 5.3).
    let address = bar0 as usize;
    // SAFETY: BAR0 is mapped as Device memory and 0x00..0x10 are documented
    // capability registers. CAPLENGTH_HCIVERSION is one 32-bit register
    // (CAPLENGTH [7:0], HCIVERSION [31:16]); QEMU's xHCI does not decode a
    // 16-bit read at +2 reliably.
    let cap = unsafe { read32(address, 0x00) };
    let caplen = (cap & 0xff) as u8;
    let hciversion = (cap >> 16) as u16;
    let hcsparams1 = unsafe { read32(address, 0x04) };
    let hcsparams2 = unsafe { read32(address, 0x08) };
    let ports = (hcsparams1 >> 24) & 0xff;
    let slots = hcsparams1 & 0xff;
    kprintln!(
        "usb: xhci hciversion={:#x} caplen={} ports={} slots={} hcsparams2={:#x}",
        hciversion,
        caplen,
        ports,
        slots,
        hcsparams2
    );
    if hciversion == 0xffff || caplen == 0xff {
        kprintln!("usb: xHCI-Register nicht lesbar (BAR nicht dekodiert?)");
    }
}
