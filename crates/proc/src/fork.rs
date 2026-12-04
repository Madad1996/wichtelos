//! `fork`/`clone`, process exit, `SIGCHLD` and `wait4`.
//!
//! # Address spaces are not cloned here
//!
//! Copy-on-write, page-table copies and user-stack setup belong to the EL0
//! runner. This crate only decides *which identity* the child gets and calls a
//! trait when the caller wants the copy:
//!
//! * [`fork_process`] performs the bookkeeping only (PID, parent link, shared
//!   ids, TLS, stack, signals) and assigns the child a fresh
//!   [`crate::table::AddressSpaceId`]. The runner then builds the actual address space and
//!   associates it with that id.
//! * [`fork_with_space`] additionally calls
//!   [`AddressSpace::clone_for_child`] and hands the resulting object back, so
//!   the runner can install it under the child's `address_space_id`.
//! * [`fork_into_space`] is the two-phase variant: the runner already created a
//!   blank child space and this call fills it via
//!   [`AddressSpace::fork_from`].
//!
//! `CLONE_VM` is supported without a copy: the child simply keeps the parent's
//! [`crate::table::AddressSpaceId`], i.e. both run on the same page tables. `CLONE_THREAD` is
//! accepted on top of that (own PID, shared address space and file table) but
//! thread-group semantics (`tgid`, shared exit, signal targeting) are not
//! modelled. Unknown `CLONE_*` bits are ignored, matching the permissive
//! Linux behaviour for flags a kernel does not implement.
use alloc::boxed::Box;
use alloc::vec::Vec;

use rkos_linux_abi::abi::Errno;

use crate::signal::{DefaultAction, Signal};
use crate::table::{Pid, ProcessTable, State, PID_IDLE, PID_INIT};

/// `CLONE_VM`: share the parent's address space instead of copying it.
pub const CLONE_VM: u64 = 0x0000_0100;
/// `CLONE_FS`: share filesystem information (`cwd`, `umask`, root).
pub const CLONE_FS: u64 = 0x0000_0200;
/// `CLONE_FILES`: share the file-descriptor table.
pub const CLONE_FILES: u64 = 0x0000_0400;
/// `CLONE_SIGHAND`: share signal handlers; requires `CLONE_VM`.
pub const CLONE_SIGHAND: u64 = 0x0000_0800;
/// `CLONE_THREAD`: create a thread of the caller; requires `CLONE_VM`.
pub const CLONE_THREAD: u64 = 0x0001_0000;
/// `CLONE_VFORK`: block the parent until the child `execve`s or exits.
pub const CLONE_VFORK: u64 = 0x0000_4000;
/// `CLONE_SETTLS`: install the `tls` argument as `TPIDR_EL0`.
pub const CLONE_SETTLS: u64 = 0x0008_0000;
/// `CLONE_PARENT_SETTID`: store the child PID at the `ptid` argument.
pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
/// `CLONE_CHILD_CLEARTID`: clear and futex-wake `ctid` when the child exits.
pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
/// `CLONE_CHILD_SETTID`: store the child PID at the `ctid` argument.
pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

/// Mask of the low byte of the clone flags: the signal sent to the parent on
/// exit (`0` = no signal).
pub const CSIGNAL: u64 = 0x0000_00ff;

/// The signal number Linux uses for `SIGCHLD`.
pub const SIGCHLD_NUMBER: u8 = 17;

/// Flags supported by [`fork_process`] (bit set = handled, unknown bits are
/// ignored).
pub const SUPPORTED_FLAGS: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_THREAD
    | CLONE_VFORK
    | CLONE_SETTLS
    | CLONE_PARENT_SETTID
    | CLONE_CHILD_CLEARTID
    | CLONE_CHILD_SETTID
    | CSIGNAL;

/// The child's address space, as far as the process layer is concerned.
///
/// Implemented by the EL0 runner (page tables, CoW); mocked in host tests. The
/// process layer never inspects the object, it only stores it or passes it back
/// to the caller.
pub trait AddressSpace {
    /// Make a copy of `self` for a new child (`fork`/`clone` without
    /// `CLONE_VM`), including copy-on-write page tables and the user stack.
    fn clone_for_child(&mut self) -> Result<Box<dyn AddressSpace>, Errno>;

    /// Fill an already allocated child address space from `parent`.
    ///
    /// The two-phase alternative to [`AddressSpace::clone_for_child`], used by
    /// [`fork_into_space`] when the runner wants to control the allocation of
    /// the child's page tables itself.
    fn fork_from(&mut self, parent: &dyn AddressSpace) -> Result<(), Errno>;
}

/// Result of [`fork_with_space`]: the new PID and, unless `CLONE_VM` was set,
/// the cloned address space the runner must install.
pub struct Forked {
    /// The child process.
    pub pid: Pid,
    /// `None` for `CLONE_VM` (shared address space), otherwise the clone.
    pub space: Option<Box<dyn AddressSpace>>,
}

/// Validate `clone(2)` flags that this layer can decide on its own.
///
/// * `CLONE_THREAD` requires `CLONE_VM` and an exit signal of `0`.
/// * `CLONE_SIGHAND` requires `CLONE_VM`.
/// * `CLONE_VFORK` cannot be combined with `CLONE_THREAD`.
/// * A non-zero `stack` must be 16-byte aligned (AArch64 stack alignment).
///
/// `EINVAL` on violation. Unknown flag bits are ignored.
pub fn validate_clone_flags(flags: u64, stack: u64) -> Result<(), Errno> {
    let exit_signal = flags & CSIGNAL;
    let share_vm = flags & CLONE_VM != 0;
    if flags & CLONE_THREAD != 0 {
        if !share_vm || exit_signal != 0 {
            return Err(Errno::Inval);
        }
        if flags & CLONE_VFORK != 0 {
            return Err(Errno::Inval);
        }
    }
    if flags & CLONE_SIGHAND != 0 && !share_vm {
        return Err(Errno::Inval);
    }
    if stack != 0 && stack & 0xf != 0 {
        return Err(Errno::Inval);
    }
    Ok(())
}

/// Create a child of `parent` (`fork`/`clone`), process bookkeeping only.
///
/// * The child gets the next free PID, `ppid = parent` and the state `Ready`.
/// * Pending signals are cleared; dispositions and the blocked mask are
///   inherited.
/// * `CLONE_FILES` shares `fd_table_owner`, otherwise the child gets a new id
///   (the caller copies the descriptors).
/// * `CLONE_VM` shares `address_space_id`, otherwise the child gets a new id
///   (the caller copies/creates the space, see [`fork_with_space`]).
/// * `CLONE_SETTLS` stores `tls`; otherwise the child inherits the parent's TLS.
/// * A non-zero `stack` becomes the child's initial stack, `0` inherits.
/// * `CLONE_VFORK` records the parent as `vfork_parent`; the caller blocks the
///   parent until the child exits or `execve`s.
/// * `CLONE_CHILD_CLEARTID`/`CLONE_PARENT_SETTID` need a user-memory write that
///   only the runner can perform; the caller sets
///   [`crate::table::Process::clear_child_tid`] on the returned child itself.
///
/// The `stack`, `ptid` and `ctid` arguments of `clone(2)` are therefore only
/// partially consumed here: `stack` is recorded, `ptid`/`ctid` are the runner's
/// job.
pub fn fork_process(
    table: &mut ProcessTable,
    parent: Pid,
    flags: u64,
    stack: u64,
    tls: u64,
) -> Result<Pid, Errno> {
    validate_clone_flags(flags, stack)?;

    let share_vm = flags & CLONE_VM != 0;
    let share_files = flags & CLONE_FILES != 0;
    let is_thread = flags & CLONE_THREAD != 0;
    let set_tls = flags & CLONE_SETTLS != 0;
    let vfork = flags & CLONE_VFORK != 0;

    // Snapshot everything the child inherits before mutating the table.
    let (parent_as, parent_fd, parent_tls, parent_stack, parent_robust, parent_tgid, parent_signals) = {
        let proc = table.get(parent).ok_or(Errno::Srch)?;
        if proc.is_zombie() {
            return Err(Errno::Srch);
        }
        (
            proc.address_space_id,
            proc.fd_table_owner,
            proc.tls,
            proc.stack,
            proc.robust_list,
            proc.tgid,
            proc.signals.clone(),
        )
    };

    let pid = table.create(parent)?;
    let address_space_id = if share_vm {
        parent_as
    } else {
        table.alloc_address_space_id()
    };
    let fd_table_owner = if share_files {
        parent_fd
    } else {
        table.alloc_fd_table_id()
    };

    let exit_signal = (flags & CSIGNAL) as u8;
    if let Some(child) = table.get_mut(pid) {
        child.state = State::Ready;
        child.tgid = if is_thread { parent_tgid } else { pid };
        child.pending_signals = 0;
        child.signals = parent_signals;
        child.address_space_id = address_space_id;
        child.fd_table_owner = fd_table_owner;
        child.tls = if set_tls { tls } else { parent_tls };
        child.robust_list = if is_thread { parent_robust } else { 0 };
        child.stack = if stack != 0 { stack } else { parent_stack };
        child.vfork_parent = if vfork { Some(parent) } else { None };
        child.exit_signal = exit_signal;
    }
    Ok(pid)
}

/// `fork` including the address-space clone.
///
/// Calls [`AddressSpace::clone_for_child`] for a non-`CLONE_VM` child and
/// returns the clone; with `CLONE_VM` the result is `None` because parent and
/// child share the same page tables. When the clone fails, the child is removed
/// again (the table is left exactly as before) and the error is returned.
pub fn fork_with_space(
    table: &mut ProcessTable,
    parent: Pid,
    flags: u64,
    stack: u64,
    tls: u64,
    parent_space: &mut dyn AddressSpace,
) -> Result<Forked, Errno> {
    let pid = fork_process(table, parent, flags, stack, tls)?;
    if flags & CLONE_VM != 0 {
        return Ok(Forked { pid, space: None });
    }
    match parent_space.clone_for_child() {
        Ok(space) => Ok(Forked {
            pid,
            space: Some(space),
        }),
        Err(err) => {
            let _ = table.remove(pid);
            Err(err)
        }
    }
}

/// `fork` into an address space the caller has already allocated.
///
/// Uses [`AddressSpace::fork_from`]; the child's `address_space_id` still comes
/// from the table, so the runner must associate `child_space` with it. With
/// `CLONE_VM` nothing is copied and the child space must be discarded. On error
/// the child is removed again.
pub fn fork_into_space(
    table: &mut ProcessTable,
    parent: Pid,
    flags: u64,
    stack: u64,
    tls: u64,
    child_space: &mut dyn AddressSpace,
    parent_space: &dyn AddressSpace,
) -> Result<Pid, Errno> {
    let pid = fork_process(table, parent, flags, stack, tls)?;
    if flags & CLONE_VM != 0 {
        return Ok(pid);
    }
    match child_space.fork_from(parent_space) {
        Ok(()) => Ok(pid),
        Err(err) => {
            let _ = table.remove(pid);
            Err(err)
        }
    }
}

/// What happened while a process exited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitReport {
    /// The process that became a zombie.
    pub pid: Pid,
    /// Its parent, if it has one different from itself.
    pub parent: Option<Pid>,
    /// `true` when `SIGCHLD` was made pending for the parent.
    pub sigchld_sent: bool,
    /// Orphans that were reparented (to init or idle), ascending.
    pub reparented: Vec<Pid>,
    /// `CLONE_VFORK` parent to wake up, if any.
    pub wake_vfork: Option<Pid>,
    /// User address the runner must clear (and futex-wake) on exit; `0` = none.
    pub clear_child_tid: u64,
}

/// Cause of death, used internally.
enum ExitCause {
    /// `exit`/`exit_group` with a status byte.
    Exited(i32),
    /// Killed by a signal; `true` when it dumped core.
    Signaled(Signal, bool),
}

/// Exit a process with a status code: it becomes a zombie, its children are
/// reparented and `SIGCHLD` is sent to the parent.
///
/// The caller (or [`crate::System`]) removes the PID from the scheduler and
/// wakes `wake_vfork`/the parent. Reaping happens later through [`wait4`] or
/// [`ProcessTable::reap_zombies`].
pub fn exit_process(table: &mut ProcessTable, pid: Pid, code: i32) -> Result<ExitReport, Errno> {
    finish_exit(table, pid, ExitCause::Exited(code))
}

/// Exit a process because of `signal` (e.g. `SIGKILL`, fatal `SIGSEGV`).
///
/// The wait status reports `WIFSIGNALED` and, for core-dumping signals, the
/// core flag.
pub fn terminate_process(
    table: &mut ProcessTable,
    pid: Pid,
    signal: Signal,
) -> Result<ExitReport, Errno> {
    let core = matches!(signal.default_action(), DefaultAction::Core);
    finish_exit(table, pid, ExitCause::Signaled(signal, core))
}

fn finish_exit(table: &mut ProcessTable, pid: Pid, cause: ExitCause) -> Result<ExitReport, Errno> {
    let (parent_pid, exit_signal, clear_child_tid, vfork_parent) = {
        let proc = table.get(pid).ok_or(Errno::Srch)?;
        if proc.is_zombie() {
            return Err(Errno::Srch);
        }
        (
            proc.ppid,
            proc.exit_signal,
            proc.clear_child_tid,
            proc.vfork_parent,
        )
    };

    // Orphans must never point at a process that is gone.
    let reparented = match reparent_target(table, pid) {
        Some(target) => table.reparent_children(pid, target),
        None => Vec::new(),
    };

    if let Some(proc) = table.get_mut(pid) {
        match cause {
            ExitCause::Exited(code) => {
                proc.exit_code = code;
                proc.term_signal = None;
                proc.core_dumped = false;
            }
            ExitCause::Signaled(signal, core) => {
                proc.exit_code = 0;
                proc.term_signal = Some(signal);
                proc.core_dumped = core;
            }
        }
        proc.state = State::Zombie;
        proc.pending_signals = 0;
        proc.vfork_parent = None;
    }

    let parent = if parent_pid == pid {
        None
    } else {
        Some(parent_pid)
    };

    // SIGCHLD is only sent when the clone asked for it (low byte of the flags).
    let mut sigchld_sent = false;
    if let Some(parent_pid) = parent {
        if exit_signal as u64 == Signal::SigChld.number() {
            if let Some(parent_proc) = table.get_mut(parent_pid) {
                if !parent_proc.is_zombie() {
                    parent_proc.raise_signal(Signal::SigChld);
                    sigchld_sent = true;
                }
            }
        }
    }

    Ok(ExitReport {
        pid,
        parent,
        sigchld_sent,
        reparented,
        wake_vfork: vfork_parent,
        clear_child_tid,
    })
}

/// `WNOHANG`: do not block if no child has exited.
pub const WNOHANG: i32 = 1;
/// `WUNTRACED`: also report stopped children (not implemented yet, accepted).
pub const WUNTRACED: i32 = 2;
/// `WCONTINUED`: also report continued children (not implemented yet).
pub const WCONTINUED: i32 = 8;

/// Outcome of [`wait4`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    /// A zombie was reaped; `status` is the Linux wait status.
    Reaped {
        /// The reaped child.
        pid: Pid,
        /// Encoded wait status (see [`encode_exit_status`] /
        /// [`encode_signal_status`]).
        status: i32,
    },
    /// A matching child exists but has not exited yet. Without `WNOHANG` the
    /// caller blocks and retries; with `WNOHANG` it returns `0` to user space.
    WouldBlock,
}

/// `wait4`: reap one zombie child of `parent`.
///
/// `pid` selects the child: `> 0` that exact child, `-1` (or `0`, process
/// groups are not modelled) any child. `pid < -1` (wait for a process group) is
/// not supported and returns `ENOSYS`.
///
/// Returns `ECHILD` when no matching child exists, [`WaitResult::Reaped`] when
/// a zombie was found (the child is removed from the table) and
/// [`WaitResult::WouldBlock`] when the child is still alive. Whether that blocks
/// is decided by the caller from `options & WNOHANG`.
pub fn wait4(
    table: &mut ProcessTable,
    parent: Pid,
    pid: i32,
    options: i32,
) -> Result<WaitResult, Errno> {
    let _ = options;
    if table.get(parent).is_none() {
        return Err(Errno::Srch);
    }
    if pid < -1 {
        return Err(Errno::NoSys);
    }
    let mut children = table.children_of(parent);
    // Threads (tgid != pid) are joined via CLONE_CHILD_CLEARTID, not wait4.
    children.retain(|child| {
        table
            .get(*child)
            .is_some_and(|process| process.tgid == process.pid)
    });
    if pid > 0 {
        children.retain(|child| *child == pid as Pid);
    }
    if children.is_empty() {
        return Err(Errno::Child);
    }
    let mut zombie = None;
    for child in children {
        if table.get(child).is_some_and(|proc| proc.is_zombie()) {
            zombie = Some(child);
            break;
        }
    }
    match zombie {
        Some(child) => {
            let status = table.get(child).map(|proc| proc.wait_status()).unwrap_or(0);
            let _ = table.remove(child);
            Ok(WaitResult::Reaped { pid: child, status })
        }
        None => Ok(WaitResult::WouldBlock),
    }
}

/// Encode a normal exit status for `wait4` (`WIFEXITED`).
pub fn encode_exit_status(code: i32) -> i32 {
    (code & 0xff) << 8
}

/// Encode a signal death for `wait4` (`WIFSIGNALED`, plus the core flag).
pub fn encode_signal_status(signal: u8, core: bool) -> i32 {
    let signal = i32::from(signal & 0x7f);
    if core {
        signal | 0x80
    } else {
        signal
    }
}

/// `WIFEXITED`: the child called `exit`.
pub fn wifexited(status: i32) -> bool {
    status & 0x7f == 0
}

/// `WEXITSTATUS`: the exit code of a normally exited child.
pub fn wexitstatus(status: i32) -> i32 {
    (status >> 8) & 0xff
}

/// `WIFSIGNALED`: the child died from a signal.
pub fn wifsignaled(status: i32) -> bool {
    let signal = status & 0x7f;
    signal != 0 && signal != 0x7f
}

/// `WTERMSIG`: the signal that killed the child.
pub fn wtermsig(status: i32) -> i32 {
    status & 0x7f
}

/// `WCOREDUMP`: the terminating signal dumped core.
pub fn wcoredump(status: i32) -> bool {
    status & 0x80 != 0
}

/// Where orphans go: init, otherwise the idle task.
fn reparent_target(table: &ProcessTable, pid: Pid) -> Option<Pid> {
    for candidate in [PID_INIT, PID_IDLE] {
        if candidate == pid {
            continue;
        }
        if let Some(proc) = table.get(candidate) {
            if !proc.is_zombie() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Convenience wrapper for `kill`: make `signal` pending on `pid`.
///
/// Kept next to `wait4`/`exit` because the two sides of parent/child signalling
/// belong together; the disposition logic lives in [`crate::signal`].
///
/// A zombie accepts the signal and drops it, exactly like Linux: the task still
/// exists until it is reaped, it just never runs again.
pub fn send_signal(table: &mut ProcessTable, pid: Pid, signal: Signal) -> Result<(), Errno> {
    let proc = table.get_mut(pid).ok_or(Errno::Srch)?;
    if !proc.is_zombie() {
        proc.raise_signal(signal);
    }
    Ok(())
}

/// `true` when `SIGCHLD` is pending for `parent` (helper for tests and for a
/// supervisor that polls instead of using `wait4`).
pub fn sigchld_pending(table: &ProcessTable, parent: Pid) -> bool {
    table
        .get(parent)
        .is_some_and(|proc| crate::signal::is_pending(proc.pending_signals, Signal::SigChld))
}
