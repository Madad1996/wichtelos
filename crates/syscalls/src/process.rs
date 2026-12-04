//! Process syscalls (`clone`/`fork`, `execve`, `wait4`).
//!
//! The heavy lifting (address-space copy, image loading, scheduling) belongs
//! to the runner and `rkos-proc`; this module only marshals the arguments and
//! maps them onto [`rkos_linux_abi::ProcessApi`]. No app or UI knowledge.

use alloc::vec::Vec;

use rkos_linux_abi::{Errno, SyscallArgs, SyscallResult, UserMemory, UserPtr};

use crate::dispatch::SyscallCtx;

/// Maximum path/argument string length.
const PATH_MAX: usize = 4096;
/// Maximum `argv`/`envp` entries.
const MAX_VECTOR: usize = 64;
/// `CLONE_PARENT_SETTID`: store the child PID at `parent_tid`.
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
/// Size of `struct rusage` on 64-bit Linux.
const RUSAGE_SIZE: usize = 144;

/// Read a NUL-terminated `argv`/`envp` vector.
fn read_string_vector(mem: &dyn UserMemory, ptr: UserPtr) -> Result<Vec<&str>, Errno> {
    let mut vector = Vec::new();
    if ptr.is_null() {
        return Ok(vector);
    }
    for index in 0..MAX_VECTOR {
        let offset = (index as u64).checked_mul(8).ok_or(Errno::Fault)?;
        let slot = ptr.checked_add(offset).ok_or(Errno::Fault)?;
        let mut raw = [0u8; 8];
        mem.copy_from_user(slot, &mut raw)?;
        let value = u64::from_le_bytes(raw);
        if value == 0 {
            return Ok(vector);
        }
        vector.push(mem.copy_string_from_user(UserPtr(value), PATH_MAX)?);
    }
    Err(Errno::Inval)
}

/// `clone(flags, stack, parent_tid, tls, child_tid)`.
///
/// On aarch64 this is the `fork(2)` primitive used by musl/Rust. `flags`
/// contains the `CLONE_*` bits and the exit signal in the low byte; the child
/// starts with `x0 = 0` (runner side). With `CLONE_PARENT_SETTID` the child PID
/// is written to `parent_tid`.
pub fn clone(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let flags = args.a0;
    let stack = args.a1;
    let parent_tid = args.a2;
    let tls = args.a3;
    let _child_tid = args.a4;

    let pid = ctx.proc.fork(flags, stack, tls)?;
    if flags & CLONE_PARENT_SETTID != 0 && parent_tid != 0 {
        ctx.mem
            .copy_to_user(UserPtr(parent_tid), &(pid as i32).to_le_bytes())?;
    }
    Ok(pid as u64)
}

/// `execve(path, argv, envp)`.
///
/// The path, `argv` and `envp` are copied out of user memory first (bounded:
/// 4096 bytes per string, 64 entries each), then handed to
/// [`rkos_linux_abi::ProcessApi::execve`].
pub fn execve(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let path_ptr = UserPtr(args.a0);
    if path_ptr.is_null() {
        return Err(Errno::Fault);
    }
    let path = ctx.mem.copy_string_from_user(path_ptr, PATH_MAX)?;
    if path.is_empty() {
        return Err(Errno::NoEnt);
    }
    let argv = read_string_vector(&*ctx.mem, UserPtr(args.a1))?;
    let envp = read_string_vector(&*ctx.mem, UserPtr(args.a2))?;
    ctx.proc.execve(path, &argv, &envp)?;
    Ok(0)
}

/// `wait4(pid, status, options, rusage)`.
///
/// `pid` follows Linux (`> 0` a specific child, `-1`/`0` any child); `options`
/// is passed through (`WNOHANG`). A reaped child returns its PID and writes the
/// encoded wait status (plus zeroed `rusage` when requested); `WNOHANG` with
/// nothing to reap returns 0.
pub fn wait4(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let pid = args.a0 as i32;
    let status_ptr = UserPtr(args.a1);
    let options = args.a2 as i32;
    let rusage_ptr = UserPtr(args.a3);

    match ctx.proc.wait4(pid, options)? {
        Some((child, status)) => {
            if !status_ptr.is_null() {
                ctx.mem.copy_to_user(status_ptr, &status.to_le_bytes())?;
            }
            if !rusage_ptr.is_null() {
                let zero = [0u8; RUSAGE_SIZE];
                ctx.mem.copy_to_user(rusage_ptr, &zero)?;
            }
            Ok(child as u64)
        }
        None => Ok(0),
    }
}
