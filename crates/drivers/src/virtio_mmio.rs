//! Minimal virtio-mmio transport driver (legacy v1 **and** modern v2).
//!
//! QEMU `virt` exposes 32 virtio-mmio transports at
//! `0x0A00_0000 + i * 0x200` (the whole window is identity mapped as
//! Device-nGnRnE by [`crate::arch::mmu`]). Devices are assigned from the
//! highest slot downwards, so a single `-device virtio-keyboard-device`
//! usually shows up at slot 31 (`0x0a003e00`); the scan therefore visits all
//! 32 slots instead of stopping at the first empty one.
//!
//! QEMU 11 still defaults `virtio-mmio.force-legacy=true`, i.e. the transport
//! reports **version 1** unless the machine is started with
//! `-global virtio-mmio.force-legacy=false`. The dashboard VM uses the default,
//! so this driver supports both the legacy register set (QueuePFN/QueueAlign)
//! and the modern one (QueueDesc/Avail/Used addresses + FEATURES_OK).
//!
//! A desktop needs **two** virtio-input transports (keyboard and tablet), so
//! up to [`MAX_RINGS`] independent ring sets can be claimed. [`VirtioMmio::find`]
//! takes the first matching device in slot order; [`VirtioMmio::find_named`]
//! additionally filters by the device's config-space name, which is how the
//! mouse driver skips the keyboard.
//!
//! # Virtqueues
//!
//! One split virtqueue (queue 0) is supported. The rings live in a static,
//! page-aligned `[u8; 8192]` in `.bss` (identity mapped), so their virtual
//! address *is* their physical address and they never move. Layout:
//!
//! | offset | ring                                                    |
//! |--------|---------------------------------------------------------|
//! | 0      | descriptor table (`16 * 16` bytes)                      |
//! | 256    | available ring (`flags`, `idx`, `ring[16]`, `used_event`)|
//! | 4096   | used ring (`flags`, `idx`, `ring[16]`, `avail_event`)   |
//!
//! The used ring sits at offset 4096 because the legacy transport computes its
//! position with `align_up(avail + 4 + 2 * num, QueueAlign)`; with a QueueAlign
//! of one page that is exactly page two. Modern mode gets the explicit
//! addresses `base`, `base + 256`, `base + 4096`.
//!
//! # Cache coherency
//!
//! The kernel RAM is mapped Normal write-back, while QEMU (and real devices)
//! read guest RAM without snooping the CPU's cache. Descriptors, the available
//! ring and outgoing buffers are cleaned with `dc civac` before the doorbell,
//! and the used ring plus incoming buffers are invalidated with `dc ivac`
//! before they are read back. The helpers live in [`crate::drivers::ramfb`].
//!
//! Polling only: interrupts are not wired up yet (the GIC is not enabled), so
//! the available ring is marked `NO_INTERRUPT` and the driver polls the used
//! ring. Every loop in this module is bounded.
use core::arch::asm;
use core::ptr;
use core::sync::atomic::{compiler_fence, Ordering};

use crate::cache;

/// First virtio-mmio transport slot on QEMU `virt`.
pub const MMIO_BASE: usize = 0x0A00_0000;
/// Distance between two transport slots.
pub const MMIO_STRIDE: usize = 0x200;
/// Number of transports exposed by QEMU `virt`.
pub const MMIO_SLOTS: usize = 32;

/// `"virt"` in little endian.
pub const MAGIC: u32 = 0x7472_6976;

/// Number of descriptors/ring entries used by this driver.
pub const QUEUE_SIZE: usize = 16;

/// Number of independent virtqueues (queues across transports) that can be
/// active at once. Each configured queue costs one 8 KiB page-aligned `.bss`
/// block, so the static ring pool is `MAX_RINGS * 8 KiB = 64 KiB`.
///
/// Current users: keyboard (1), tablet (1), virtio-blk (1), virtio-net (RX+TX
/// = 2) and virtio-snd (control+tx = 2) fit into 8 with one spare.
pub const MAX_RINGS: usize = 8;

// virtio-input config space (relative to the transport base).
const REG_CONFIG_SELECT: usize = 0x100;
const REG_CONFIG_SUBSEL: usize = 0x101;
const REG_CONFIG_SIZE: usize = 0x102;
const REG_CONFIG_DATA: usize = 0x108;

/// `VIRTIO_INPUT_CFG_ID_NAME`: the device name string.
pub const VIRTIO_INPUT_CFG_ID_NAME: u8 = 1;
/// `VIRTIO_INPUT_CFG_ABS_INFO`: `struct virtio_input_absinfo` for one axis.
pub const VIRTIO_INPUT_CFG_ABS_INFO: u8 = 0x12;

const DESC_OFF: usize = 0;
const AVAIL_OFF: usize = QUEUE_SIZE * core::mem::size_of::<Descriptor>();
const USED_OFF: usize = 4096;
const RING_MEM_SIZE: usize = 8192;

// Register offsets (identical for legacy and modern).
const REG_MAGIC: usize = 0x000;
const REG_VERSION: usize = 0x004;
const REG_DEVICE_ID: usize = 0x008;
const REG_DEVICE_FEATURES: usize = 0x010;
const REG_DEVICE_FEATURES_SEL: usize = 0x014;
const REG_DRIVER_FEATURES: usize = 0x020;
const REG_DRIVER_FEATURES_SEL: usize = 0x024;
const REG_GUEST_PAGE_SIZE: usize = 0x028; // legacy only
const REG_QUEUE_SEL: usize = 0x030;
const REG_QUEUE_NUM_MAX: usize = 0x034;
const REG_QUEUE_NUM: usize = 0x038;
const REG_QUEUE_ALIGN: usize = 0x03c; // legacy only
const REG_QUEUE_PFN: usize = 0x040; // legacy only
const REG_QUEUE_READY: usize = 0x044; // modern only
const REG_QUEUE_NOTIFY: usize = 0x050;
const REG_INTERRUPT_STATUS: usize = 0x060;
const REG_INTERRUPT_ACK: usize = 0x064;
const REG_STATUS: usize = 0x070;
const REG_QUEUE_DESC_LOW: usize = 0x080;
const REG_QUEUE_DESC_HIGH: usize = 0x084;
// Modern (version 2) register layout: avail at 0x090, used at 0x0a0. The
// 0x088/0x090 values belong to the legacy layout, which this driver drives
// through QueuePFN instead.
const REG_QUEUE_AVAIL_LOW: usize = 0x090;
const REG_QUEUE_AVAIL_HIGH: usize = 0x094;
const REG_QUEUE_USED_LOW: usize = 0x0a0;
const REG_QUEUE_USED_HIGH: usize = 0x0a4;

/// Device status bits.
pub const STATUS_ACKNOWLEDGE: u32 = 1;
pub const STATUS_DRIVER: u32 = 2;
pub const STATUS_DRIVER_OK: u32 = 4;
pub const STATUS_FEATURES_OK: u32 = 8;
pub const STATUS_NEEDS_RESET: u32 = 64;
pub const STATUS_FAILED: u32 = 128;

/// Feature bit 32 (`VIRTIO_F_VERSION_1`), modern transports only.
const VIRTIO_F_VERSION_1: u64 = 1 << 32;

/// Descriptor flag: the descriptor is followed by `next`.
const VIRTQ_DESC_F_NEXT: u16 = 1;

/// Descriptor flag: the device writes into the buffer.
const VIRTQ_DESC_F_WRITE: u16 = 2;

/// Available-ring flag: do not send interrupts (we poll).
const VRING_AVAIL_F_NO_INTERRUPT: u16 = 1;

/// Feature bit 32 is negotiated (`true` for modern transports).
pub const fn version_1_bit() -> u64 {
    VIRTIO_F_VERSION_1
}

#[inline]
unsafe fn read32(base: usize, offset: usize) -> u32 {
    // SAFETY: `base + offset` is inside the identity-mapped virtio-mmio
    // window; callers only use documented register offsets.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

#[inline]
unsafe fn write32(base: usize, offset: usize, value: u32) {
    // SAFETY: see `read32`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) }
}

#[inline]
unsafe fn read8(base: usize, offset: usize) -> u8 {
    // SAFETY: see `read32`; config space is byte addressable.
    unsafe { ptr::read_volatile((base + offset) as *const u8) }
}

#[inline]
unsafe fn write8(base: usize, offset: usize, value: u8) {
    // SAFETY: see `read8`.
    unsafe { ptr::write_volatile((base + offset) as *mut u8, value) }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C, align(2))]
struct AvailRing {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
    used_event: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UsedElem {
    id: u32,
    len: u32,
}

#[repr(C, align(4))]
struct UsedRing {
    flags: u16,
    idx: u16,
    ring: [UsedElem; QUEUE_SIZE],
    avail_event: u16,
}

/// Page-aligned backing store for the single supported virtqueue.
#[repr(C, align(4096))]
struct RingMem {
    bytes: [u8; RING_MEM_SIZE],
}

// SAFETY: the kernel is single-threaded; this memory is only touched through
// raw pointers and is never handed out as a Rust reference.
static mut RING_MEMS: [RingMem; MAX_RINGS] = [
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
    RingMem {
        bytes: [0; RING_MEM_SIZE],
    },
];
/// One flag per ring set: `true` once a transport owns it.
static mut RING_CLAIMED: [bool; MAX_RINGS] = [false; MAX_RINGS];
/// MMIO base bound by the ring at the same index (`0` = none). Guards against
/// binding the same device twice (e.g. a tablet-only boot where the keyboard
/// driver fell back to the first input device).
static mut BOUND_BASES: [usize; MAX_RINGS] = [0; MAX_RINGS];

fn ring_base(index: usize) -> usize {
    // SAFETY: taking the address of a static does not create a reference and
    // the kernel is single-threaded. `index < MAX_RINGS` is guaranteed by the
    // callers (it comes from a successful `claim_ring`).
    unsafe { core::ptr::addr_of_mut!(RING_MEMS[index].bytes) as usize }
}

fn claim_ring() -> Option<usize> {
    // SAFETY: single-threaded kernel; the flags guard the static ring memory
    // against a second setup. Raw pointers avoid creating a `&mut` to a
    // `static mut`.
    unsafe {
        let flags = core::ptr::addr_of_mut!(RING_CLAIMED) as *mut bool;
        for index in 0..MAX_RINGS {
            if !*flags.add(index) {
                *flags.add(index) = true;
                return Some(index);
            }
        }
    }
    None
}

fn release_ring(index: usize) {
    // SAFETY: single-threaded kernel, same flag as `claim_ring`.
    unsafe {
        if index < MAX_RINGS {
            let flags = core::ptr::addr_of_mut!(RING_CLAIMED) as *mut bool;
            *flags.add(index) = false;
        }
    }
}

fn base_is_bound(base: usize) -> bool {
    // SAFETY: single-threaded kernel; raw pointer avoids a `static mut` reference.
    unsafe {
        let bases = core::ptr::addr_of!(BOUND_BASES) as *const usize;
        (0..MAX_RINGS).any(|index| *bases.add(index) == base)
    }
}

fn mark_base_bound(ring: usize, base: usize) {
    // SAFETY: `ring < MAX_RINGS` comes from `claim_ring`; single-threaded.
    unsafe {
        let bases = core::ptr::addr_of_mut!(BOUND_BASES) as *mut usize;
        *bases.add(ring) = base;
    }
}

fn desc_ptr(ring: usize) -> *mut Descriptor {
    (ring_base(ring) + DESC_OFF) as *mut Descriptor
}

fn avail_ptr(ring: usize) -> *mut AvailRing {
    (ring_base(ring) + AVAIL_OFF) as *mut AvailRing
}

fn used_ptr(ring: usize) -> *mut UsedRing {
    (ring_base(ring) + USED_OFF) as *mut UsedRing
}

/// Maximum number of queues one transport can configure (virtio-snd uses 4).
const MAX_QUEUES: usize = 4;

#[derive(Clone, Copy)]
struct QueueState {
    /// Index into the static ring sets; `usize::MAX` = unconfigured.
    ring: usize,
    size: u16,
    /// Bitmask of descriptors currently owned by the device.
    desc_used: u32,
    /// Last used-ring index consumed by the driver.
    last_used: u16,
    ready: bool,
}

impl QueueState {
    const fn empty() -> Self {
        Self {
            ring: usize::MAX,
            size: 0,
            desc_used: 0,
            last_used: 0,
            ready: false,
        }
    }
}

/// One virtio-mmio transport with up to [`MAX_QUEUES`] configured split
/// virtqueues (for virtio-snd: control = 0, tx = 2).
///
/// The struct itself is small and movable; all device-visible memory lives in
/// the static [`RING_MEMS`] and in buffers owned by the caller.
pub struct VirtioMmio {
    base: usize,
    device_id: u32,
    version: u32,
    /// Feature bits actually negotiated with the device.
    features: u64,
    queues: [QueueState; MAX_QUEUES],
}

impl VirtioMmio {
    /// Scan all 32 virtio-mmio slots for `device_id` and bring up queue 0.
    ///
    /// Up to [`MAX_RINGS`] queue rings can be active at once; a call returns
    /// `None` once every ring set is claimed.
    pub fn find(device_id: u32) -> Option<Self> {
        Self::find_filtered(device_id, None, &[0], 0)
    }

    /// Like [`VirtioMmio::find`], but only accepts a device whose config-space
    /// input name contains `name_contains`.
    ///
    /// This is how the mouse driver selects the tablet while the keyboard
    /// driver keeps the keyboard: both are virtio-input devices (id 18) and
    /// the slots are assigned in no guaranteed order.
    pub fn find_named(device_id: u32, name_contains: &str) -> Option<Self> {
        Self::find_filtered(device_id, Some(name_contains), &[0], 0)
    }

    /// Find `device_id` and configure exactly `queues` (in the given order).
    ///
    /// All requested queues are set up before `DRIVER_OK`; this is what
    /// virtio-snd needs (control queue 0 and tx queue 2) so the device never
    /// sees a partially configured queue set.
    pub fn find_with_queues(device_id: u32, queues: &[u16]) -> Option<Self> {
        Self::find_filtered(device_id, None, queues, 0)
    }

    /// Find `device_id`, negotiate `requested` feature bits and configure
    /// exactly `queues`.
    ///
    /// Only bits the device actually offers are accepted (the driver never
    /// writes an unoffered bit); the result is available through
    /// [`VirtioMmio::negotiated_features`]. This is what virtio-net needs for
    /// `VIRTIO_NET_F_MAC`/`VIRTIO_NET_F_STATUS`.
    pub fn find_with_queues_and_features(
        device_id: u32,
        queues: &[u16],
        requested: u64,
    ) -> Option<Self> {
        Self::find_filtered(device_id, None, queues, requested)
    }

    fn find_filtered(
        device_id: u32,
        name_contains: Option<&str>,
        queue_indices: &[u16],
        requested_features: u64,
    ) -> Option<Self> {
        if queue_indices.is_empty() || queue_indices.len() > MAX_QUEUES {
            return None;
        }
        for (position, &queue) in queue_indices.iter().enumerate() {
            if queue as usize >= MAX_QUEUES || queue_indices[..position].contains(&queue) {
                return None;
            }
        }

        // Claim one ring per requested queue up front.
        let mut rings = [usize::MAX; MAX_QUEUES];
        for index in 0..queue_indices.len() {
            match claim_ring() {
                Some(ring) => rings[index] = ring,
                None => {
                    rkos_log::logln!("virtio: no free ring memory ({} in use)", MAX_RINGS);
                    release_rings(&rings);
                    return None;
                }
            }
        }

        for slot in 0..MMIO_SLOTS {
            let base = MMIO_BASE + slot * MMIO_STRIDE;
            // SAFETY: the whole 2 MiB virtio window is mapped as Device memory.
            let magic = unsafe { read32(base, REG_MAGIC) };
            if magic != MAGIC {
                continue;
            }
            let version = unsafe { read32(base, REG_VERSION) };
            let id = unsafe { read32(base, REG_DEVICE_ID) };
            if id != device_id {
                continue;
            }
            if base_is_bound(base) {
                continue;
            }
            if let Some(needle) = name_contains {
                let mut name = [0u8; 128];
                let matches = match read_input_name_at(base, &mut name) {
                    Some(len) => core::str::from_utf8(&name[..len])
                        .map(|text| text.contains(needle))
                        .unwrap_or(false),
                    None => false,
                };
                if !matches {
                    continue;
                }
            }
            if version != 1 && version != 2 {
                rkos_log::logln!(
                    "virtio: mmio[{}] @ {:#x} id={} unsupported version {}",
                    slot,
                    base,
                    id,
                    version
                );
                release_rings(&rings);
                return None;
            }

            let features = match setup_device(base, version, requested_features) {
                Ok(features) => features,
                Err(reason) => {
                    rkos_log::logln!(
                        "virtio: mmio[{}] @ {:#x} id={} device setup failed: {}",
                        slot,
                        base,
                        id,
                        reason
                    );
                    release_rings(&rings);
                    return None;
                }
            };

            let mut states = [QueueState::empty(); MAX_QUEUES];
            for (position, &queue) in queue_indices.iter().enumerate() {
                let ring = rings[position];
                // Claim and clear the static ring before the device can see it.
                // SAFETY: single-threaded; `claim_ring` handed this ring out
                // exclusively.
                unsafe {
                    ptr::write_bytes(ring_base(ring) as *mut u8, 0, RING_MEM_SIZE);
                }
                match setup_queue(base, ring, version, queue) {
                    Ok(size) => {
                        states[queue as usize] = QueueState {
                            ring,
                            size,
                            desc_used: 0,
                            last_used: 0,
                            ready: true,
                        };
                    }
                    Err(reason) => {
                        rkos_log::logln!(
                            "virtio: mmio[{}] @ {:#x} id={} queue {} setup failed: {}",
                            slot,
                            base,
                            id,
                            queue,
                            reason
                        );
                        release_rings(&rings);
                        return None;
                    }
                }
            }

            if let Err(reason) = set_driver_ok(base, version) {
                rkos_log::logln!(
                    "virtio: mmio[{}] @ {:#x} id={} DRIVER_OK failed: {}",
                    slot,
                    base,
                    id,
                    reason
                );
                release_rings(&rings);
                return None;
            }

            rkos_log::logln!(
                "virtio: mmio[{}] @ {:#x} id={} version={} queues={:?} features={:#x} (ring {})",
                slot,
                base,
                id,
                version,
                queue_indices,
                features,
                rings[0]
            );
            mark_base_bound(rings[0], base);
            return Some(Self {
                base,
                device_id: id,
                version,
                features,
                queues: states,
            });
        }
        release_rings(&rings);
        None
    }

    /// MMIO base address of this transport.
    pub fn base(&self) -> usize {
        self.base
    }

    /// Virtio device id (e.g. 18 = input, 2 = block, 25 = sound).
    pub fn device_id(&self) -> u32 {
        self.device_id
    }

    /// Transport version: 1 (legacy) or 2 (modern).
    pub fn version(&self) -> u32 {
        self.version
    }

    /// `true` when the legacy register set is in use.
    pub fn is_legacy(&self) -> bool {
        self.version == 1
    }

    /// Feature bits negotiated with the device (after `FEATURES_OK`).
    pub fn negotiated_features(&self) -> u64 {
        self.features
    }

    /// Read a little-endian `u16` from the device configuration space.
    ///
    /// virtio-net's `status` field (link up/down) is at offset 6.
    pub fn config_u16(&self, offset: usize) -> Option<u16> {
        if offset & 1 != 0 || offset + 2 > 0x100 {
            return None;
        }
        // SAFETY: the config window `0x100..0x200` is identity mapped.
        unsafe {
            Some(ptr::read_volatile(
                (self.base + 0x100 + offset) as *const u16,
            ))
        }
    }

    /// Negotiated size of queue 0.
    pub fn queue_size(&self) -> u16 {
        self.queue_size_of(0)
    }

    /// Negotiated size of `queue` (0 when the queue is not configured).
    pub fn queue_size_of(&self, queue: u16) -> u16 {
        self.queues
            .get(queue as usize)
            .map(|state| state.size)
            .unwrap_or(0)
    }

    /// `true` when `queue` was configured successfully.
    pub fn queue_ready(&self, queue: u16) -> bool {
        self.queues
            .get(queue as usize)
            .map(|state| state.ready)
            .unwrap_or(false)
    }

    /// Read the virtio-input device name from config space (`select=1`).
    ///
    /// Returns the number of bytes written into `out` (without NUL). Best
    /// effort: returns `None` if the config space does not answer sanely.
    pub fn input_name(&self, out: &mut [u8]) -> Option<usize> {
        read_input_name_at(self.base, out)
    }

    /// Post one buffer to queue 0.
    pub fn queue_add_buffer(&mut self, addr: u64, len: u32, device_writes: bool) -> Option<u16> {
        self.queue_add_buffer_on(0, addr, len, device_writes)
    }

    /// Post one single-descriptor buffer to `queue`.
    ///
    /// `addr` must be the identity-mapped physical address of `len` bytes of
    /// kernel RAM. `device_writes` sets `VIRTQ_DESC_F_WRITE` (device -> driver).
    /// Returns the descriptor id used, or `None` if all descriptors are busy.
    pub fn queue_add_buffer_on(
        &mut self,
        queue: u16,
        addr: u64,
        len: u32,
        device_writes: bool,
    ) -> Option<u16> {
        let state = self.queues.get_mut(queue as usize)?;
        if !state.ready || state.size == 0 {
            return None;
        }
        let id = alloc_desc_in(state)?;
        let size = state.size;
        // SAFETY: the descriptor id is in `0..size`, the rings are owned by
        // this driver and `addr/len` describe caller-provided RAM.
        unsafe {
            let descriptor = desc_ptr(state.ring).add(id as usize);
            (*descriptor).addr = addr;
            (*descriptor).len = len;
            (*descriptor).flags = if device_writes { VIRTQ_DESC_F_WRITE } else { 0 };
            (*descriptor).next = 0;

            let avail = avail_ptr(state.ring);
            let index = (*avail).idx;
            let slot = (index as usize) % size as usize;
            (*avail).ring[slot] = id;
            compiler_fence(Ordering::SeqCst);
            (*avail).idx = index.wrapping_add(1);
            compiler_fence(Ordering::SeqCst);

            cache::dc_clean_invalidate(
                desc_ptr(state.ring) as usize,
                QUEUE_SIZE * core::mem::size_of::<Descriptor>(),
            );
            cache::dc_clean_invalidate(avail as usize, core::mem::size_of::<AvailRing>());
            if len > 0 {
                cache::dc_clean_invalidate(addr as usize, len as usize);
            }
        }
        self.notify_on(queue);
        Some(id)
    }

    /// Pop one completed single-descriptor buffer from queue 0.
    pub fn queue_used_pop(&mut self) -> Option<(u16, u32)> {
        self.queue_used_pop_on(0)
    }

    /// Pop one completed single-descriptor buffer from `queue`.
    pub fn queue_used_pop_on(&mut self, queue: u16) -> Option<(u16, u32)> {
        let state = self.queues.get_mut(queue as usize)?;
        if !state.ready || state.size == 0 {
            return None;
        }
        // SAFETY: the rings are owned by this driver; the device may have
        // written into the used ring, so drop stale cache lines first.
        unsafe {
            let used = used_ptr(state.ring);
            cache::dc_invalidate(used as usize, core::mem::size_of::<UsedRing>());
            let index = (*used).idx;
            if index == state.last_used {
                return None;
            }
            let slot = (state.last_used as usize) % state.size as usize;
            let elem = (*used).ring[slot];
            state.last_used = state.last_used.wrapping_add(1);

            let id = elem.id;
            if id >= state.size as u32 {
                return None;
            }
            state.desc_used &= !(1u32 << id);

            let descriptor = *desc_ptr(state.ring).add(id as usize);
            if descriptor.len > 0 {
                cache::dc_invalidate(descriptor.addr as usize, descriptor.len as usize);
            }
            Some((id as u16, elem.len))
        }
    }

    /// Read the 64 bit device feature set.
    ///
    /// Legacy transports only expose the low 32 bits (`VIRTIO_F_VERSION_1`
    /// does not exist there); modern transports are read through the feature
    /// selector registers. The selector is restored to 0 afterwards.
    pub fn device_features(&self) -> u64 {
        // SAFETY: documented read-only feature registers in the mapped window.
        unsafe {
            write32(self.base, REG_DEVICE_FEATURES_SEL, 0);
            let low = read32(self.base, REG_DEVICE_FEATURES) as u64;
            if self.version == 1 {
                return low;
            }
            write32(self.base, REG_DEVICE_FEATURES_SEL, 1);
            let high = read32(self.base, REG_DEVICE_FEATURES) as u64;
            write32(self.base, REG_DEVICE_FEATURES_SEL, 0);
            low | (high << 32)
        }
    }

    /// Read a little-endian `u32` from the device configuration space.
    ///
    /// `offset` is relative to the config window at `0x100` and must be 4-byte
    /// aligned. Returns `None` for an offset outside the 256-byte window.
    pub fn config_u32(&self, offset: usize) -> Option<u32> {
        if offset & 3 != 0 || offset + 4 > 0x100 {
            return None;
        }
        // SAFETY: the config window `0x100..0x200` is identity mapped.
        unsafe {
            Some(ptr::read_volatile(
                (self.base + 0x100 + offset) as *const u32,
            ))
        }
    }

    /// Read a little-endian `u64` from the device configuration space.
    ///
    /// virtio-blk's `capacity` is at offset 0.
    pub fn config_u64(&self, offset: usize) -> Option<u64> {
        let low = self.config_u32(offset)? as u64;
        let high = self.config_u32(offset + 4)? as u64;
        Some(low | (high << 32))
    }

    /// Post a chain of buffers to queue 0 as one request.
    pub fn queue_add_chain(&mut self, buffers: &[(u64, u32, bool)]) -> Option<u16> {
        self.queue_add_chain_on(0, buffers)
    }

    /// Post a chain of buffers to `queue` as one request.
    ///
    /// `buffers` are `(physical address, length, device_writes)` in chain
    /// order; the first entry becomes the head referenced by the available
    /// ring. All descriptors are made visible to the device (descriptor table,
    /// available ring and every buffer) before the doorbell. Returns the head
    /// descriptor id, or `None` when the queue is full or `buffers` is empty.
    pub fn queue_add_chain_on(&mut self, queue: u16, buffers: &[(u64, u32, bool)]) -> Option<u16> {
        let state = self.queues.get_mut(queue as usize)?;
        if !state.ready || state.size == 0 || buffers.is_empty() {
            return None;
        }
        if buffers.len() > state.size as usize {
            return None;
        }
        let size = state.size;

        // Reserve `buffers.len()` free descriptors, keeping their ids.
        let mut ids = [0u16; QUEUE_SIZE];
        let mut count = 0usize;
        for index in 0..size {
            if state.desc_used & (1u32 << index) == 0 {
                ids[count] = index;
                count += 1;
                if count == buffers.len() {
                    break;
                }
            }
        }
        if count < buffers.len() {
            return None;
        }
        for id in &ids[..count] {
            state.desc_used |= 1u32 << id;
        }

        // SAFETY: the descriptor ids are in `0..size`, the rings belong to
        // this transport and every buffer is caller-owned RAM.
        unsafe {
            let table = desc_ptr(state.ring);
            for (index, (addr, len, device_writes)) in buffers.iter().enumerate() {
                let descriptor = table.add(ids[index] as usize);
                let mut flags = if *device_writes {
                    VIRTQ_DESC_F_WRITE
                } else {
                    0
                };
                if index + 1 < count {
                    flags |= VIRTQ_DESC_F_NEXT;
                }
                (*descriptor).addr = *addr;
                (*descriptor).len = *len;
                (*descriptor).flags = flags;
                (*descriptor).next = if index + 1 < count { ids[index + 1] } else { 0 };
            }

            let avail = avail_ptr(state.ring);
            let index = (*avail).idx;
            let slot = (index as usize) % size as usize;
            (*avail).ring[slot] = ids[0];
            compiler_fence(Ordering::SeqCst);
            (*avail).idx = index.wrapping_add(1);
            compiler_fence(Ordering::SeqCst);

            cache::dc_clean_invalidate(
                table as usize,
                QUEUE_SIZE * core::mem::size_of::<Descriptor>(),
            );
            cache::dc_clean_invalidate(avail as usize, core::mem::size_of::<AvailRing>());
            for (addr, len, _) in buffers {
                if *len > 0 {
                    cache::dc_clean_invalidate(*addr as usize, *len as usize);
                }
            }
        }
        self.notify_on(queue);
        Some(ids[0])
    }

    /// Pop one completed descriptor chain from queue 0.
    pub fn queue_used_pop_chain(&mut self) -> Option<(u16, u32)> {
        self.queue_used_pop_chain_on(0)
    }

    /// Pop one completed descriptor chain from `queue`.
    ///
    /// Walks the `next` links from the head returned by the device, clears
    /// every descriptor in the chain and cache-invalidates every buffer so the
    /// caller can read what the device wrote (e.g. data + status byte for
    /// virtio-blk). Returns `(head descriptor id, used length)`.
    pub fn queue_used_pop_chain_on(&mut self, queue: u16) -> Option<(u16, u32)> {
        let state = self.queues.get_mut(queue as usize)?;
        if !state.ready || state.size == 0 {
            return None;
        }
        // SAFETY: the rings are owned by this transport; the device may have
        // written the used ring and the chain buffers, so drop stale cache
        // lines before reading them.
        unsafe {
            let used = used_ptr(state.ring);
            cache::dc_invalidate(used as usize, core::mem::size_of::<UsedRing>());
            let index = (*used).idx;
            if index == state.last_used {
                return None;
            }
            let slot = (state.last_used as usize) % state.size as usize;
            let elem = (*used).ring[slot];
            state.last_used = state.last_used.wrapping_add(1);

            let head = elem.id;
            if head >= state.size as u32 {
                return None;
            }

            let table = desc_ptr(state.ring);
            let mut id = head as u16;
            let mut steps = 0usize;
            loop {
                if id >= state.size {
                    break;
                }
                state.desc_used &= !(1u32 << id);
                let descriptor = *table.add(id as usize);
                if descriptor.len > 0 {
                    cache::dc_invalidate(descriptor.addr as usize, descriptor.len as usize);
                }
                if descriptor.flags & VIRTQ_DESC_F_NEXT == 0 {
                    break;
                }
                id = descriptor.next;
                steps += 1;
                if steps > state.size as usize {
                    break;
                }
            }
            Some((head as u16, elem.len))
        }
    }

    fn notify_on(&mut self, queue: u16) {
        // SAFETY: QueueNotify is a write-only 32 bit register in the mapped
        // window. The `dsb sy` orders the ring writes before the doorbell.
        unsafe {
            asm!("dsb sy", options(nostack));
            write32(self.base, REG_QUEUE_NOTIFY, queue as u32);
            asm!("dsb sy", options(nostack));
        }
    }

    /// Acknowledge and clear the transport interrupt status (best effort).
    pub fn acknowledge_interrupts(&mut self) {
        // SAFETY: read-only status + write-1-to-clear register.
        unsafe {
            let status = read32(self.base, REG_INTERRUPT_STATUS);
            if status != 0 {
                write32(self.base, REG_INTERRUPT_ACK, status);
            }
        }
    }
}

fn alloc_desc_in(state: &mut QueueState) -> Option<u16> {
    for index in 0..state.size {
        let bit = 1u32 << index;
        if state.desc_used & bit == 0 {
            state.desc_used |= bit;
            return Some(index);
        }
    }
    None
}

fn release_rings(rings: &[usize; MAX_QUEUES]) {
    for &ring in rings {
        if ring != usize::MAX {
            release_ring(ring);
        }
    }
}

/// Read the virtio-input device name at an arbitrary transport base.
///
/// Used by [`VirtioMmio::find_named`] before a ring is bound to the device.
fn read_input_name_at(base: usize, out: &mut [u8]) -> Option<usize> {
    if out.is_empty() {
        return None;
    }
    // SAFETY: config space starts at 0x100 inside the mapped window; the
    // virtio-input config structure is 0x108 + 128 bytes.
    unsafe {
        write8(base, REG_CONFIG_SELECT, VIRTIO_INPUT_CFG_ID_NAME);
        write8(base, REG_CONFIG_SUBSEL, 0);
        let size = read8(base, REG_CONFIG_SIZE) as usize;
        if size == 0 || size > 128 {
            return None;
        }
        let n = size.min(out.len());
        for (index, byte) in out.iter_mut().take(n).enumerate() {
            *byte = read8(base, REG_CONFIG_DATA + index);
        }
        Some(n)
    }
}

/// Bring the device into the ACKNOWLEDGE/DRIVER state and negotiate features.
///
/// Does **not** set DRIVER_OK: all requested queues are configured first.
fn setup_device(base: usize, version: u32, requested: u64) -> Result<u64, &'static str> {
    // SAFETY: documented virtio-mmio registers, single-threaded bring-up.
    unsafe {
        write32(base, REG_STATUS, 0);
        write32(base, REG_STATUS, STATUS_ACKNOWLEDGE);
        write32(base, REG_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);

        if version == 1 {
            // Legacy: only the low 32 feature bits exist (VIRTIO_F_VERSION_1
            // is not offered there). Negotiate the offered subset.
            write32(base, REG_DEVICE_FEATURES_SEL, 0);
            let offered = read32(base, REG_DEVICE_FEATURES) as u64;
            let negotiated = requested & offered;
            write32(base, REG_DRIVER_FEATURES_SEL, 0);
            write32(base, REG_DRIVER_FEATURES, negotiated as u32);
            // Interpret QueuePFN with 4 KiB pages.
            write32(base, REG_GUEST_PAGE_SIZE, 4096);
            return Ok(negotiated);
        }

        // Modern: read the 64 bit feature set and require VERSION_1.
        write32(base, REG_DEVICE_FEATURES_SEL, 0);
        let features_lo = read32(base, REG_DEVICE_FEATURES) as u64;
        write32(base, REG_DEVICE_FEATURES_SEL, 1);
        let features_hi = read32(base, REG_DEVICE_FEATURES) as u64;
        let offered = features_lo | (features_hi << 32);
        if offered & VIRTIO_F_VERSION_1 == 0 {
            return Err("VIRTIO_F_VERSION_1 not offered");
        }
        // VERSION_1 is mandatory; every other requested bit is best effort.
        let negotiated = (requested | VIRTIO_F_VERSION_1) & offered;
        write32(base, REG_DRIVER_FEATURES_SEL, 1);
        write32(base, REG_DRIVER_FEATURES, (negotiated >> 32) as u32);
        write32(base, REG_DRIVER_FEATURES_SEL, 0);
        write32(base, REG_DRIVER_FEATURES, negotiated as u32);

        write32(
            base,
            REG_STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
        );
        if read32(base, REG_STATUS) & STATUS_FEATURES_OK == 0 {
            return Err("FEATURES_OK rejected");
        }
        Ok(negotiated)
    }
}

/// Set DRIVER_OK after all requested queues are configured.
fn set_driver_ok(base: usize, version: u32) -> Result<(), &'static str> {
    let mut status = STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK;
    if version == 2 {
        status |= STATUS_FEATURES_OK;
    }
    // SAFETY: documented status register.
    unsafe {
        write32(base, REG_STATUS, status);
        if read32(base, REG_STATUS) & STATUS_FAILED != 0 {
            return Err("device reported FAILED after DRIVER_OK");
        }
    }
    Ok(())
}

/// Configure queue `queue_index` on a device that is in DRIVER state.
fn setup_queue(
    base: usize,
    ring: usize,
    version: u32,
    queue_index: u16,
) -> Result<u16, &'static str> {
    if version == 1 {
        setup_queue_legacy(base, ring, queue_index)
    } else {
        setup_queue_modern(base, ring, queue_index)
    }
}

fn setup_queue_legacy(base: usize, ring: usize, queue_index: u16) -> Result<u16, &'static str> {
    // SAFETY: documented virtio-mmio registers, single-threaded bring-up.
    unsafe {
        write32(base, REG_QUEUE_SEL, queue_index as u32);
        let max = read32(base, REG_QUEUE_NUM_MAX);
        if max == 0 {
            return Err("queue not available");
        }
        let size = core::cmp::min(max, QUEUE_SIZE as u32) as u16;
        write32(base, REG_QUEUE_NUM, size as u32);

        // Used ring alignment: one page, matching USED_OFF.
        write32(base, REG_QUEUE_ALIGN, 4096);

        // Suppress interrupts; the driver polls the used ring.
        (*avail_ptr(ring)).flags = VRING_AVAIL_F_NO_INTERRUPT;
        cache::dc_clean_invalidate(ring_base(ring), RING_MEM_SIZE);

        // QueuePFN = physical address >> guest page shift (12).
        write32(base, REG_QUEUE_PFN, (ring_base(ring) >> 12) as u32);

        if read32(base, REG_STATUS) & STATUS_FAILED != 0 {
            return Err("device reported FAILED during queue setup");
        }
        Ok(size)
    }
}

fn setup_queue_modern(base: usize, ring: usize, queue_index: u16) -> Result<u16, &'static str> {
    // SAFETY: documented virtio-mmio registers, single-threaded bring-up.
    unsafe {
        write32(base, REG_QUEUE_SEL, queue_index as u32);
        let max = read32(base, REG_QUEUE_NUM_MAX);
        if max == 0 {
            return Err("queue not available");
        }
        let size = core::cmp::min(max, QUEUE_SIZE as u32) as u16;
        write32(base, REG_QUEUE_NUM, size as u32);

        (*avail_ptr(ring)).flags = VRING_AVAIL_F_NO_INTERRUPT;
        cache::dc_clean_invalidate(ring_base(ring), RING_MEM_SIZE);

        let base_addr = ring_base(ring) as u64;
        let desc = base_addr + DESC_OFF as u64;
        let avail = base_addr + AVAIL_OFF as u64;
        let used = base_addr + USED_OFF as u64;
        write32(base, REG_QUEUE_DESC_LOW, desc as u32);
        write32(base, REG_QUEUE_DESC_HIGH, (desc >> 32) as u32);
        write32(base, REG_QUEUE_AVAIL_LOW, avail as u32);
        write32(base, REG_QUEUE_AVAIL_HIGH, (avail >> 32) as u32);
        write32(base, REG_QUEUE_USED_LOW, used as u32);
        write32(base, REG_QUEUE_USED_HIGH, (used >> 32) as u32);
        write32(base, REG_QUEUE_READY, 1);

        if read32(base, REG_STATUS) & STATUS_FAILED != 0 {
            return Err("device reported FAILED during queue setup");
        }
        Ok(size)
    }
}
