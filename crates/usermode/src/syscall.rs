//! Syscall dispatch glue for the EL0 runner.
//!
//! [`crate::entry::rkos_usermode_svc`] decodes the Linux AArch64 SVC ABI
//! (`x8` = number, `x0..x5` = arguments, result in `x0`) and delegates to a
//! [`SyscallHandler`]. `exit`/`exit_group` are intercepted by the runner so it
//! can leave EL0 and make [`crate::entry::run_until_exit`] return.
//!
//! [`BasicSyscalls`] is deliberately small: it exists so the first EL0
//! self-tests (a raw `svc` binary, a static musl hello world) can write to the
//! console. The full BusyBox syscall table belongs in a later component and
//! can plug into the same trait.

use rkos_linux_abi::abi::NR;
use rkos_linux_abi::traits::Console;
use rkos_linux_abi::{Errno, Syscall, SyscallResult, UserMemory, UserPtr};

use crate::context::UserContext;
use crate::space::UserSpace;

/// New EL0 context after a successful `execve`.
///
/// The handler has already replaced the contents of the `UserSpace` and built
/// the new initial stack; the runner only has to load these registers and
/// `eret` to `entry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecContext {
    /// New ELF entry point.
    pub entry: u64,
    /// New user stack pointer (argc/argv/auxv already written).
    pub sp: u64,
    /// New `TPIDR_EL0` (0 for a fresh static binary).
    pub tpidr_el0: u64,
}

/// Kernel-side implementation of the Linux syscall table.
pub trait SyscallHandler {
    /// Handle one syscall. `space` is the calling process' address space.
    fn syscall(&mut self, call: Syscall, space: &mut UserSpace) -> SyscallResult;

    /// Called once when the process exits via `exit`/`exit_group`.
    fn on_exit(&mut self, _code: i32) {}

    /// A non-SVC EL0 exception ended the process (data/instruction abort,
    /// alignment fault, ...). The kernel logs the crash with its PID; `kind`
    /// is a short label ("data abort", ...). The default does nothing.
    fn on_fault(&mut self, _esr: u64, _far: u64, _elr: u64, _kind: &'static str) {}

    /// Called by the runner *before* [`SyscallHandler::syscall`] with the EL0
    /// register state at the `svc` (program counter already advanced past the
    /// instruction, `x0..x30`, `SP_EL0`, `SPSR_EL1`, `TPIDR_EL0`).
    ///
    /// A handler that has to resume a process later — `fork` (start the child
    /// where the parent left off, with `x0 = 0`) and `wait4` (run the child
    /// while the parent waits) — stores this context and passes it back to
    /// [`crate::entry::run_until_exit`]. The default does nothing.
    fn set_context(&mut self, _context: UserContext) {}

    /// `true` when the current syscall must yield to the kernel scheduler
    /// instead of returning to EL0 (blocked child, e.g. `poll`/`read`/`sleep`).
    ///
    /// The runner leaves EL0 without advancing the saved PC, so the syscall is
    /// re-executed when the process is resumed.
    fn take_block(&mut self) -> bool {
        false
    }

    /// Return a pending `execve` result after [`SyscallHandler::syscall`].
    ///
    /// The handler must already have reset `space` and loaded the new image;
    /// the runner will switch to `entry`/`sp` instead of returning the syscall
    /// result in `x0`.
    fn take_exec(&mut self) -> Option<ExecContext> {
        None
    }
}

/// A handler that reports `ENOSYS` for everything. Useful to prove the EL0
/// entry path without providing a syscall table.
pub struct DenyAll;

impl SyscallHandler for DenyAll {
    fn syscall(&mut self, _call: Syscall, _space: &mut UserSpace) -> SyscallResult {
        Err(Errno::NoSys)
    }
}

const CHUNK: usize = 256;

/// Minimal console-backed syscall handler.
///
/// Supported: `write`, `writev`, `read`, `exit` (intercepted by the runner),
/// `exit_group` (intercepted), `brk`, `set_tid_address`, `rt_sigprocmask`,
/// `set_robust_list`, `getpid`, `getppid`, `gettid`, `getuid`, `geteuid`,
/// `getgid`, `getegid`, `sched_yield`. Everything else returns `ENOSYS`.
pub struct BasicSyscalls<C: Console> {
    console: C,
}

impl<C: Console> BasicSyscalls<C> {
    pub fn new(console: C) -> Self {
        Self { console }
    }

    pub fn console(&mut self) -> &mut C {
        &mut self.console
    }

    fn write_fd(&mut self, space: &UserSpace, fd: u64, ptr: u64, len: u64) -> SyscallResult {
        if fd != 1 && fd != 2 {
            return Err(Errno::BadF);
        }
        let mut remaining = len;
        let mut address = ptr;
        let mut written = 0u64;
        let mut buffer = [0u8; CHUNK];
        while remaining > 0 {
            let n = core::cmp::min(remaining, CHUNK as u64) as usize;
            let slice = &mut buffer[..n];
            space
                .copy_from_user(UserPtr::new(address), slice)
                .map_err(|_| Errno::Fault)?;
            let done = self.console.write(slice)?;
            written += done as u64;
            if done < n {
                break;
            }
            remaining -= n as u64;
            address = match address.checked_add(n as u64) {
                Some(value) => value,
                None => break,
            };
        }
        Ok(written)
    }
}

impl<C: Console> SyscallHandler for BasicSyscalls<C> {
    fn syscall(&mut self, call: Syscall, space: &mut UserSpace) -> SyscallResult {
        match call.number {
            NR::write => self.write_fd(space, call.args.a0, call.args.a1, call.args.a2),
            NR::writev => {
                let fd = call.args.a0;
                let iov = call.args.a1;
                let count = call.args.a2.min(16);
                let mut total = 0u64;
                for i in 0..count {
                    let entry = match iov.checked_add(i * 16) {
                        Some(value) => value,
                        None => return Err(Errno::Inval),
                    };
                    let base = space.read_u64(entry).map_err(|_| Errno::Fault)?;
                    let len = space.read_u64(entry + 8).map_err(|_| Errno::Fault)?;
                    let done = self.write_fd(space, fd, base, len)?;
                    total += done;
                    if done < len {
                        break;
                    }
                }
                Ok(total)
            }
            NR::read => {
                let fd = call.args.a0;
                let ptr = call.args.a1;
                let len = call.args.a2;
                if fd != 0 {
                    return Err(Errno::BadF);
                }
                let n = core::cmp::min(len, CHUNK as u64) as usize;
                let mut buffer = [0u8; CHUNK];
                match self.console.read(&mut buffer[..n]) {
                    Ok(done) => {
                        space
                            .copy_to_user(UserPtr::new(ptr), &buffer[..done])
                            .map_err(|_| Errno::Fault)?;
                        Ok(done as u64)
                    }
                    Err(Errno::Again) => Err(Errno::Again),
                    Err(error) => Err(error),
                }
            }
            NR::brk => Ok(space.brk(call.args.a0)),
            NR::set_tid_address => Ok(1),
            NR::rt_sigprocmask => Ok(0),
            NR::set_robust_list => Ok(0),
            NR::sched_yield => Ok(0),
            NR::getpid | NR::gettid => Ok(1),
            NR::getppid => Ok(0),
            NR::getuid | NR::geteuid | NR::getgid | NR::getegid => Ok(0),
            _ => Err(Errno::NoSys),
        }
    }
}
