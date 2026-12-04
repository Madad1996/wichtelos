//! rkos network extensions (deliberately outside the Linux syscall table).
//!
//! `net_ping` is used by the terminal's `ping` command while userland socket
//! syscalls are still a separate milestone.

use rkos_linux_abi::{Errno, SyscallArgs, SyscallResult};

use crate::dispatch::SyscallCtx;

/// `rkos_net_ping(ip: u32, timeout_ms: u64) -> rtt_ms`.
pub fn net_ping(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let packed = args.a0 as u32;
    let ip = packed.to_be_bytes();
    if ip == [0, 0, 0, 0] {
        return Err(Errno::Inval);
    }
    let timeout_ms = args.a1;
    ctx.proc.net_ping(ip, timeout_ms)
}
