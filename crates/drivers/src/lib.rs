//! rkos device drivers (QEMU `virt`).
//!
//! - [`uart`]: PL011 serial console
//! - [`ramfb`]: fw_cfg based QEMU framebuffer
//! - [`virtio_mmio`]: virtio-mmio transport (queues, doorbells)
//! - [`virtio_input`]: virtio input device (keyboard)
//! - [`virtio_mouse`]: virtio tablet/mouse (absolute pointer)
//! - [`virtio_blk`]: virtio block device (persistent disk)
//! - [`virtio_net`]: virtio network device (raw Ethernet frames)
//! - [`gic`]: ARM GICv2 (timer interrupt)
//! - [`pl031`]: ARM PL031 real-time clock
//! - [`virtio_snd`]: virtio-sound playback (software mixer output)
#![no_std]

extern crate alloc;

pub mod cache;
pub mod framebuffer;
pub mod gic;
pub mod pl031;
pub mod ramfb;
pub mod uart;
pub mod virtio_blk;
pub mod virtio_input;
pub mod virtio_mmio;
pub mod virtio_mouse;
pub mod virtio_net;
pub mod virtio_snd;
