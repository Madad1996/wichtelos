//! Network helpers for EL0 apps (rkos extensions, no Linux ABI numbers).
//!
//! `ping` wraps `rkos_net_ping`, the kernel's ICMP echo extension. It returns
//! the round-trip time in milliseconds; the error is a Linux errno value
//! (`ENODEV` without a NIC, `ETIMEDOUT` when no reply arrived, `ENOSYS` when
//! the kernel has no network support).

use core::arch::asm;

use rkos_linux_abi::abi::NR;

/// ICMP echo to `ip` with a timeout; returns the round-trip time in ms.
pub fn ping(ip: [u8; 4], timeout_ms: u64) -> Result<u64, i32> {
    let packed = u32::from_be_bytes(ip) as u64;
    let ret: i64;
    // SAFETY: `svc #0` is the rkos/Linux syscall entry; the kernel validates
    // the arguments. No memory is dereferenced here.
    unsafe {
        asm!(
            "svc #0",
            in("x8") NR::rkos_net_ping,
            inlateout("x0") packed => ret,
            in("x1") timeout_ms,
            options(nostack)
        );
    }
    if ret < 0 {
        Err((-ret) as i32)
    } else {
        Ok(ret as u64)
    }
}
