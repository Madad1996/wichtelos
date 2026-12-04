//! Resource syscalls: `/dev/fb0` ioctls + mmap, memfd + ftruncate, RTC clock.

mod common;

use common::*;
use rkos_linux_abi::ioctl::{
    FBIOGET_FSCREENINFO, FBIOGET_VSCREENINFO, FB_FORMAT_BGR32, RKIO_FB_FLUSH, RKIO_FB_INFO,
    RKIO_FB_MODE_GET, RKIO_FB_MODE_SET,
};
use rkos_linux_abi::mmap::MAP_SHARED;
use rkos_linux_abi::{Errno, NR};
use rkos_syscalls::mem::{PROT_READ, PROT_WRITE, USER_MMAP_BASE};
use rkos_syscalls::misc::{CLOCK_MONOTONIC, CLOCK_REALTIME};

const RW: u64 = PROT_READ | PROT_WRITE;

#[test]
fn fb_info_ioctl_reports_size_stride_format_and_addr() {
    let mut h = Harness::new();
    let fd = h.files.add_fb(MockFb::default()) as u64;
    let info = h.user_buf(24);
    assert_eq!(h.call(NR::ioctl, [fd, RKIO_FB_INFO, info, 0, 0, 0]), Ok(0));
    let bytes = h.get(info, 24);
    assert_eq!(read_u32(&bytes, 0), 1024, "width");
    assert_eq!(read_u32(&bytes, 4), 768, "height");
    assert_eq!(read_u32(&bytes, 8), 1024, "stride_px");
    assert_eq!(read_u32(&bytes, 12), FB_FORMAT_BGR32, "format");
    assert_eq!(read_u64(&bytes, 16), FB_PHYS, "addr");
}

#[test]
fn linux_fbdev_compat_ioctls_use_the_same_device() {
    let mut h = Harness::new();
    let fb = MockFb::default();
    let fd = h.files.add_fb(fb) as u64;

    let var = h.user_buf(160);
    assert_eq!(
        h.call(NR::ioctl, [fd, FBIOGET_VSCREENINFO, var, 0, 0, 0]),
        Ok(0)
    );
    let var_bytes = h.get(var, 160);
    assert_eq!(read_u32(&var_bytes, 0), fb.width);
    assert_eq!(read_u32(&var_bytes, 4), fb.height);
    assert_eq!(read_u32(&var_bytes, 24), 32, "bits_per_pixel");

    let fix = h.user_buf(80);
    assert_eq!(
        h.call(NR::ioctl, [fd, FBIOGET_FSCREENINFO, fix, 0, 0, 0]),
        Ok(0)
    );
    let fix_bytes = h.get(fix, 80);
    assert_eq!(read_u32(&fix_bytes, 48), fb.stride_px * 4, "line_length");
    assert_eq!(read_u64(&fix_bytes, 16), FB_PHYS, "smem_start");
}

#[test]
fn fb_setmode_1280x720_then_getmode_reads_it_back() {
    let mut h = Harness::new();
    let fd = h.files.add_fb(MockFb::default()) as u64;
    let mode = h.user_buf(8);
    let mut request = [0u8; 8];
    request[0..4].copy_from_slice(&1280u32.to_le_bytes());
    request[4..8].copy_from_slice(&720u32.to_le_bytes());
    h.put(mode, &request);

    assert_eq!(
        h.call(NR::ioctl, [fd, RKIO_FB_MODE_SET, mode, 0, 0, 0]),
        Ok(0)
    );
    let readback = h.user_buf(8);
    assert_eq!(
        h.call(NR::ioctl, [fd, RKIO_FB_MODE_GET, readback, 0, 0, 0]),
        Ok(0)
    );
    let bytes = h.get(readback, 8);
    assert_eq!(read_u32(&bytes, 0), 1280);
    assert_eq!(read_u32(&bytes, 4), 720);
}

#[test]
fn fb_ioctls_report_unsupported_gop_and_invalid_modes() {
    let mut h = Harness::new();
    let fixed = MockFb {
        fixed_mode: true,
        ..MockFb::default()
    };
    let fd = h.files.add_fb(fixed) as u64;
    let mode = h.user_buf(8);
    h.put(mode, &[1u8; 8]);
    assert_eq!(
        h.call(NR::ioctl, [fd, RKIO_FB_MODE_SET, mode, 0, 0, 0]),
        Err(Errno::NotSupp),
        "GOP backend cannot switch modes"
    );

    let mut request = [0u8; 8];
    request[0..4].copy_from_slice(&0u32.to_le_bytes());
    request[4..8].copy_from_slice(&720u32.to_le_bytes());
    h.put(mode, &request);
    let flexible = h.files.add_fb(MockFb::default()) as u64;
    assert_eq!(
        h.call(NR::ioctl, [flexible, RKIO_FB_MODE_SET, mode, 0, 0, 0]),
        Err(Errno::Inval),
        "zero width is invalid"
    );

    assert_eq!(
        h.call(NR::ioctl, [flexible, RKIO_FB_FLUSH, 0, 0, 0, 0]),
        Ok(0)
    );
    assert_eq!(
        h.call(NR::ioctl, [flexible, 0x1234, mode, 0, 0, 0]),
        Err(Errno::NotTy)
    );
    assert_eq!(
        h.call(NR::ioctl, [99, RKIO_FB_INFO, mode, 0, 0, 0]),
        Err(Errno::BadF)
    );
}

#[test]
fn fb_mmap_maps_the_physical_window_and_munmap_removes_it() {
    let mut h = Harness::new();
    let fb = MockFb::default();
    let size = (fb.stride_px as u64) * (fb.height as u64) * 4;
    let fd = h.files.add_fb(fb) as u64;

    let address = h
        .call(NR::mmap, [0, size, RW, MAP_SHARED, fd, 0])
        .expect("fb mmap failed");
    assert_eq!(address, USER_MMAP_BASE);
    assert_eq!(h.mem.phys_maps, vec![(address, FB_PHYS, size)]);

    // The DE writes a pixel into its mapping (host mock).
    h.put(address, &[0x11, 0x22, 0x33, 0x44]);
    assert_eq!(h.get(address, 4), [0x11, 0x22, 0x33, 0x44]);

    assert_eq!(h.call(NR::munmap, [address, size, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.mem.unmaps, vec![(address, size)]);
}

#[test]
fn fb_mmap_rejects_alignment_size_and_fd_errors() {
    let mut h = Harness::new();
    let fb = MockFb::default();
    let size = (fb.stride_px as u64) * (fb.height as u64) * 4;
    let fd = h.files.add_fb(fb) as u64;

    // Length too small / zero.
    assert_eq!(
        h.call(NR::mmap, [0, 0, RW, MAP_SHARED, fd, 0]),
        Err(Errno::Inval)
    );
    // Mapping larger than the framebuffer ("buffer too small").
    assert_eq!(
        h.call(NR::mmap, [0, size + 4096, RW, MAP_SHARED, fd, 0]),
        Err(Errno::Inval)
    );
    // Unaligned offset.
    assert_eq!(
        h.call(NR::mmap, [0, 4096, RW, MAP_SHARED, fd, 1]),
        Err(Errno::Inval)
    );
    // Wrong fd / non-mappable file.
    assert_eq!(
        h.call(NR::mmap, [0, 4096, RW, MAP_SHARED, 99, 0]),
        Err(Errno::BadF)
    );
    let plain = h.files.add_file(b"x") as u64;
    assert_eq!(
        h.call(NR::mmap, [0, 4096, RW, MAP_SHARED, plain, 0]),
        Err(Errno::NotSupp)
    );
}

#[test]
fn memfd_ftruncate_and_mmap_share_one_physical_buffer() {
    let mut h = Harness::new();
    let name = h.put_str("de-shm");
    let fd = h
        .call(NR::memfd_create, [name, 0, 0, 0, 0, 0])
        .expect("memfd_create failed");

    assert_eq!(h.call(NR::ftruncate, [fd, 0x4000, 0, 0, 0, 0]), Ok(0));

    // Two mappings of the same memfd (as two processes would do after
    // SCM_RIGHTS) must refer to the same physical base.
    let first = h
        .call(NR::mmap, [0, 0x4000, RW, MAP_SHARED, fd, 0])
        .expect("memfd mmap failed");
    let second = h
        .call(NR::mmap, [0, 0x4000, RW, MAP_SHARED, fd, 0])
        .expect("second memfd mmap failed");
    assert_ne!(first, second);
    assert_eq!(h.mem.phys_maps.len(), 2);
    assert_eq!(h.mem.phys_maps[0].1, h.mem.phys_maps[1].1);
    assert_ne!(h.mem.phys_maps[0].0, h.mem.phys_maps[1].0);
    h.put(first, b"pixel");
    assert_eq!(h.get(first, 5), b"pixel");

    assert_eq!(h.files.file(fd as i32).data.len(), 0x4000);
    assert_eq!(h.call(NR::ftruncate, [fd, 0x2000, 0, 0, 0, 0]), Ok(0));
    assert_eq!(h.files.file(fd as i32).data.len(), 0x2000);
    // Now the old 16 KiB mapping no longer fits the file.
    assert_eq!(
        h.call(NR::mmap, [0, 0x4000, RW, MAP_SHARED, fd, 0]),
        Err(Errno::Inval)
    );

    assert_eq!(
        h.call(NR::memfd_create, [0, 0, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert_eq!(
        h.call(NR::memfd_create, [name, 8, 0, 0, 0, 0]),
        Err(Errno::Inval)
    );
}

#[test]
fn rtc_realtime_and_boottime_are_distinct() {
    let mut h = Harness::new();
    h.epoch_ms = 12_345;
    h.clock.monotonic_ms = 12_345;
    h.clock.realtime_ms = 1_700_000_123_456;

    let tp = h.user_buf(16);
    assert_eq!(
        h.call(NR::clock_gettime, [CLOCK_MONOTONIC as u64, tp, 0, 0, 0, 0]),
        Ok(0)
    );
    let boot = h.get(tp, 16);
    assert_eq!(read_i64(&boot, 0), 12);
    assert_eq!(read_i64(&boot, 8), 345_000_000);

    assert_eq!(
        h.call(NR::clock_gettime, [CLOCK_REALTIME as u64, tp, 0, 0, 0, 0]),
        Ok(0)
    );
    let wall = h.get(tp, 16);
    assert_eq!(read_i64(&wall, 0), 1_700_000_123);
    assert_eq!(read_i64(&wall, 8), 456_000_000);

    let tv = h.user_buf(16);
    assert_eq!(h.call(NR::gettimeofday, [tv, 0, 0, 0, 0, 0]), Ok(0));
    let time = h.get(tv, 16);
    assert_eq!(read_i64(&time, 0), 1_700_000_123);
}
