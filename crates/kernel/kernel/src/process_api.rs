//! Process service of the kernel: `rkos-proc` behind the syscall layer.
//!
//! `docs/STRUCTURE.md` makes `/system/start` the first userland process and
//! `fork`/`execve`/`wait4` the only way to start the desktop and the apps. This
//! module is the kernel-side adapter:
//!
//! * it owns the single [`rkos_proc::System`] of the boot (process table +
//!   scheduler state),
//! * it keeps the per-process runtime ([`UserSpace`] + saved EL0 context) that
//!   `rkos-proc` deliberately does not own,
//! * it implements [`rkos_linux_abi::ProcessApi`] for the syscall table.
//!
//! # Sequential process model (transition path)
//!
//! The EL0 runner (`crates/usermode`) has no context-switch API yet: one
//! `run_until_exit` call owns the CPU until the process exits. The kernel
//! therefore runs processes *sequentially*:
//!
//! * `clone(2)` clones the parent's address space
//!   ([`UserSpace::fork_from`]) and stores the child's start context — the
//!   parent's `svc` frame with `x0 = 0`.
//! * The child runs when the parent calls `wait4` (the classic
//!   `fork(); execve(); wait4()` pattern): the kernel re-enters the runner with
//!   the child's context, the child runs to completion, and the parent's
//!   `wait4` returns the reaped status. `WNOHANG` never runs the child.
//! * `execve` replaces the image in the process' own address space
//!   ([`UserSpace::reset`]/load) and reports the new entry via `take_exec`.
//!
//! Everything the child does (`execve`, nested `fork`/`wait4`) works
//! recursively. The limitation is scheduling, not process semantics: a child
//! only starts when its parent waits. True preemption needs a runner switch API
//! (save/restore an EL0 context and switch between two address spaces); the
//! per-process space and resume context that such a switch would need are
//! already stored here, and `rkos_proc::Scheduler` can then be driven from the
//! timer interrupt without changing the data model.
//!
//! No drivers, no VFS policy, no UI: paths and descriptors belong to the
//! caller; this module only knows processes.

use alloc::string::String;
use alloc::vec::Vec;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::ProcessApi;
use rkos_proc as proc;
use rkos_usermode::context::UserContext;
use rkos_usermode::space::UserSpace;

/// Address space reserved for the brk heap (kept clear of the kernel map).
pub const USER_BRK_BASE: u64 = 0x0000_0000_2000_0000;
/// End of the brk window.
pub const USER_BRK_LIMIT: u64 = 0x0000_0000_3F00_0000;
/// First address handed out by anonymous `mmap`.
pub const USER_MMAP_BASE: u64 = 0x0000_0020_0000_0000;
/// End of the anonymous `mmap` window.
pub const USER_MMAP_END: u64 = 0x0000_0030_0000_0000;
/// Initial user stack size per process (1 MiB).
pub const STACK_SIZE: u64 = 1024 * 1024;

/// Why a process left the CPU in a blocking syscall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockReason {
    /// `ppoll`/`pselect6` (waiting for input or a timeout).
    Poll,
    /// `nanosleep`/`clock_nanosleep`.
    Sleep,
    /// `wait4` without `WNOHANG` (waiting for a child).
    Wait,
    /// `sched_yield` or a used-up syscall quantum.
    Yield,
    /// `futex(FUTEX_WAIT)`: woken by address (or timeout).
    Futex { addr: u64, private: bool },
    /// Blocking socket read (`recvmsg`/`poll`): woken when the peer sends.
    Socket { fd: i32 },
}

impl BlockReason {
    /// Short name for the kernel log.
    pub const fn as_str(self) -> &'static str {
        match self {
            BlockReason::Poll => "poll",
            BlockReason::Sleep => "sleep",
            BlockReason::Wait => "wait4",
            BlockReason::Yield => "yield",
            BlockReason::Futex { .. } => "futex",
            BlockReason::Socket { .. } => "socket",
        }
    }
}

/// A parked process: why and until when.
///
/// The run-queue helpers below are the extension point for a global scheduler;
/// the current kernel uses the nested `run_child`/`run_runnable` slices, so the
/// struct is only exercised when that path grows into a full scheduler.
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct Block {
    reason: BlockReason,
    /// Wake-up time (`None` = only an event wakes it; the scheduler uses a
    /// fallback timeout for poll to stay live).
    deadline_ms: Option<u64>,
}

/// Per-process runtime that `rkos-proc` does not own.
struct Slot {
    pid: proc::Pid,
    /// Thread-group id (leader's PID); `pid` for an ordinary process.
    tgid: proc::Pid,
    /// The address space, while the process is not running. Threads leave this
    /// `None` and use the group leader's space.
    space: Option<UserSpace>,
    /// Where to resume the process (the EL0 context at its last `svc`).
    context: UserContext,
    /// Program break and `mmap` cursor, owned by the handler.
    brk: u64,
    mmap_hint: u64,
    /// Set while the process waits in a blocking syscall.
    blocked: Option<Block>,
    /// Absolute deadline of the last honoured `nanosleep` (for the retry).
    sleep_until: Option<u64>,
    /// x0..x5 of the syscall that parked this process. A resumed syscall must
    /// not read x0: it holds the previous syscall's return value.
    saved_args: Option<[u64; 6]>,
    /// `CLONE_CHILD_CLEARTID` address: cleared (and futex-woken) on exit.
    clear_child_tid: u64,
    /// Working directory (`chdir`/`getcwd`), always absolute.
    cwd: String,
}

/// The kernel's process service.
pub struct ProcessService {
    system: proc::System,
    slots: Vec<Slot>,
    /// Last process/thread that got a scheduling slice (round-robin cursor).
    last_scheduled: Option<proc::Pid>,
    /// The last syscall parked the process (`futex`/blocking) and the runner
    /// must leave EL0.
    block_requested: bool,
    /// Throttle for `proc: futex wait/wake` (1/s).
    futex_log_ms: u64,
    /// PID 1 asked for a userland soft restart (`reboot` with the rkos
    /// command); the boot runner performs the teardown.
    userland_restart: bool,
}

impl ProcessService {
    /// Create the service with PID 0 (idle) and PID 1 (init).
    pub fn new() -> Self {
        Self {
            system: proc::System::boot(),
            slots: Vec::new(),
            last_scheduled: None,
            block_requested: false,
            futex_log_ms: 0,
            userland_restart: false,
        }
    }

    /// Read access to the process table/scheduler.
    pub fn system(&self) -> &proc::System {
        &self.system
    }

    /// Write access (the kernel records exits and wakes parents itself).
    pub fn system_mut(&mut self) -> &mut proc::System {
        &mut self.system
    }

    /// Register a freshly loaded program as a process.
    ///
    /// PID 1 is `/system/start`; every later program (self-test, drained child)
    /// gets the next free PID as a child of init. Returns the PID.
    pub fn spawn_program(&mut self, space: UserSpace, context: UserContext) -> Result<proc::Pid, Errno> {
        let pid = if self.slot(proc::PID_INIT).is_none() {
            proc::PID_INIT
        } else {
            self.system.table.create(proc::PID_INIT)?
        };
        self.slots.push(Slot {
            pid,
            tgid: pid,
            space: Some(space),
            context,
            brk: USER_BRK_BASE,
            mmap_hint: USER_MMAP_BASE,
            blocked: None,
            sleep_until: None,
            saved_args: None,
            clear_child_tid: 0,
            cwd: String::from("/"),
        });
        if let Some(process) = self.system.table.get_mut(pid) {
            process.state = proc::State::Ready;
        }
        self.system.sched.spawn(pid);
        Ok(pid)
    }

    /// Take the address space out for a run; put it back with [`Self::put_space`].
    pub fn take_space(&mut self, pid: proc::Pid) -> Option<UserSpace> {
        self.slot_mut(pid)?.space.take()
    }

    /// Return a process' address space after it stopped running.
    pub fn put_space(&mut self, pid: proc::Pid, space: UserSpace) {
        let owner = match self.slot(pid) {
            Some(slot) if slot.space.is_none() && slot.tgid != pid => slot.tgid,
            _ => pid,
        };
        if let Some(slot) = self.slot_mut(owner) {
            slot.space = Some(space);
        }
    }

    /// The saved resume context of a process.
    pub fn context(&self, pid: proc::Pid) -> Option<UserContext> {
        self.slot(pid).map(|slot| slot.context)
    }

    /// Update the saved resume context (the runner reports it with every SVC).
    pub fn set_context(&mut self, pid: proc::Pid, context: UserContext) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.context = context;
        }
    }

    /// Program break of a process.
    pub fn brk(&self, pid: proc::Pid) -> u64 {
        let owner = self.tgid_of(pid);
        self.slot(owner).map_or(USER_BRK_BASE, |slot| slot.brk)
    }

    /// Store the program break of the **thread group** after `brk`.
    pub fn set_brk(&mut self, pid: proc::Pid, brk: u64) {
        let owner = self.tgid_of(pid);
        if let Some(slot) = self.slot_mut(owner) {
            slot.brk = brk;
        }
    }

    /// Next `mmap` address of a process (shared by all threads of the TGID).
    pub fn mmap_hint(&self, pid: proc::Pid) -> u64 {
        let owner = self.tgid_of(pid);
        self.slot(owner).map_or(USER_MMAP_BASE, |slot| slot.mmap_hint)
    }

    /// Store the `mmap` cursor on the TGID leader, never on a single thread.
    pub fn set_mmap_hint(&mut self, pid: proc::Pid, hint: u64) {
        let owner = self.tgid_of(pid);
        if let Some(slot) = self.slot_mut(owner) {
            slot.mmap_hint = hint;
        }
    }

    /// `clone(2)`: create the process-table entry and store the child runtime.
    ///
    /// `space` must already be the cloned address space
    /// ([`UserSpace::fork_from`]); `context` is the parent context at the `svc`
    /// with `x0 = 0`. `flags` carries the `CLONE_*` bits and the exit signal.
    pub fn fork_child(
        &mut self,
        parent: proc::Pid,
        flags: u64,
        tls: u64,
        space: UserSpace,
        context: UserContext,
    ) -> Result<proc::Pid, Errno> {
        let child = proc::fork_process(&mut self.system.table, parent, flags, 0, tls)?;
        let (brk, mmap_hint, parent_cwd) = self
            .slot(parent)
            .map(|slot| (slot.brk, slot.mmap_hint, slot.cwd.clone()))
            .unwrap_or((USER_BRK_BASE, USER_MMAP_BASE, String::from("/")));
        self.slots.push(Slot {
            pid: child,
            tgid: child,
            space: Some(space),
            context,
            brk,
            mmap_hint,
            blocked: None,
            sleep_until: None,
            saved_args: None,
            clear_child_tid: 0,
            cwd: parent_cwd,
        });
        self.system.sched.spawn(child);
        Ok(child)
    }

    /// All children of `parent` that can run right now (space present, not
    /// parked, not a zombie), ascending by PID.
    /// Every process/thread that can run right now (global run queue view).
    ///
    /// Threads are included through their group's space, so a thread whose
    /// main thread is parked in `futex`/`wait4` still gets slices and can wake
    /// the waiter.
    pub fn runnable_processes(&self, exclude: proc::Pid) -> Vec<proc::Pid> {
        self.slots
            .iter()
            .filter(|slot| slot.pid != exclude)
            .filter(|slot| slot.blocked.is_none())
            .filter(|slot| {
                slot.space.is_some()
                    || (slot.tgid != slot.pid
                        && self.slot(slot.tgid).is_some_and(|leader| leader.space.is_some()))
            })
            .filter(|slot| {
                self.system
                    .table
                    .get(slot.pid)
                    .is_some_and(|process| !process.is_zombie())
            })
            .map(|slot| slot.pid)
            .collect()
    }

    pub fn children_with_runtime(&self, parent: proc::Pid) -> Vec<proc::Pid> {
        self.system
            .table
            .children_of(parent)
            .into_iter()
            .filter(|pid| {
                self.slot(*pid).is_some_and(|slot| {
                    slot.space.is_some() && slot.blocked.is_none()
                }) && self
                    .system
                    .table
                    .get(*pid)
                    .is_some_and(|process| !process.is_zombie())
            })
            .collect()
    }

    /// The child that ran most recently (round-robin start point).
    pub fn last_scheduled(&self) -> Option<proc::Pid> {
        self.last_scheduled
    }

    /// Remember the child that just got a slice.
    pub fn set_last_scheduled(&mut self, pid: proc::Pid) {
        self.last_scheduled = Some(pid);
    }

    /// The next runnable child of `parent` that still has an unexecuted start
    /// context, honouring the `wait4` selector (`-1`/`0` = any, `> 0` = one).
    pub fn next_child(&self, parent: proc::Pid, which: i32) -> Option<proc::Pid> {
        self.system
            .table
            .children_of(parent)
            .into_iter()
            .find(|pid| {
                (which <= 0 || *pid == which as proc::Pid)
                    && self
                        .slot(*pid)
                        .is_some_and(|slot| slot.space.is_some() && slot.blocked.is_none())
                    && self
                        .system
                        .table
                        .get(*pid)
                        .is_some_and(|process| !process.is_zombie())
            })
    }

    /// All children of `parent` (including zombies; callers skip those).
    pub fn children(&self, parent: proc::Pid) -> Vec<proc::Pid> {
        self.system.table.children_of(parent)
    }

    /// Take the runtime of a child before running it.
    pub fn take_runtime(&mut self, pid: proc::Pid) -> Option<(UserSpace, UserContext)> {
        let (own_space, tgid, context) = {
            let slot = self.slot(pid)?;
            (slot.space.is_some(), slot.tgid, slot.context)
        };
        let owner = if own_space { pid } else { tgid };
        let space = self.slot_mut(owner)?.space.take()?;
        Some((space, context))
    }

    /// Record a normal exit (`exit`/`exit_group`) and notify the parent.
    pub fn exit_child(&mut self, pid: proc::Pid, code: i32) -> Result<proc::ExitReport, Errno> {
        let report = proc::exit_process(&mut self.system.table, pid, code)?;
        self.system.sched.remove(pid);
        if let Some(parent) = report.parent {
            self.wake(parent);
        }
        Ok(report)
    }

    /// Record a fatal fault as `SIGSEGV` death.
    pub fn kill_child(&mut self, pid: proc::Pid) -> Result<proc::ExitReport, Errno> {
        let report = proc::terminate_process(&mut self.system.table, pid, proc::Signal::SigSegv)?;
        self.system.sched.remove(pid);
        if let Some(parent) = report.parent {
            self.wake(parent);
        }
        Ok(report)
    }

    /// Reap one zombie child (`wait4` bookkeeping).
    pub fn reap(
        &mut self,
        parent: proc::Pid,
        which: i32,
        options: i32,
    ) -> Result<Option<(proc::Pid, i32)>, Errno> {
        match proc::wait4(&mut self.system.table, parent, which, options)? {
            proc::WaitResult::Reaped { pid, status } => Ok(Some((pid, status))),
            proc::WaitResult::WouldBlock => Ok(None),
        }
    }

    /// Forget a reaped process and release its address space.
    pub fn forget(&mut self, pid: proc::Pid) {
        self.system.sched.remove(pid);
        if let Some(index) = self.slots.iter().position(|slot| slot.pid == pid) {
            let mut slot = self.slots.remove(index);
            if let Some(mut space) = slot.space.take() {
                space.destroy();
            }
        }
    }

    /// Drop the slot of a process that never started (failed `fork`).
    pub fn discard(&mut self, pid: proc::Pid) {
        self.forget(pid);
        let _ = self.system.table.remove(pid);
    }

    // -----------------------------------------------------------------------
    // Cooperative scheduling (while-blocking)
    // -----------------------------------------------------------------------

    /// Park the running process: it is taken out of the run queue and resumes
    /// from `context` (which must carry the syscall result in `x0`).
    pub fn block_current(
        &mut self,
        pid: proc::Pid,
        reason: BlockReason,
        deadline_ms: Option<u64>,
        context: UserContext,
    ) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.blocked = Some(Block {
                reason,
                deadline_ms,
            });
            slot.context = context;
        }
        if let Some(process) = self.system.table.get_mut(pid) {
            process.state = proc::State::Blocked;
        }
        self.system.sched.block(pid);
    }

    /// Round-robin yield: the process stays runnable and moves to the tail of
    /// the run queue. `context` carries the syscall result in `x0`.
    pub fn yield_current(&mut self, pid: proc::Pid, context: UserContext) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.blocked = None;
            slot.context = context;
        }
        if let Some(process) = self.system.table.get_mut(pid) {
            if !process.is_zombie() {
                process.state = proc::State::Ready;
            }
        }
        self.system.sched.remove(pid);
        self.system.sched.spawn(pid);
    }

    /// Make a parked process runnable again (event or timeout).
    pub fn wake(&mut self, pid: proc::Pid) {
        // Threads share their group's address space (`space == None`), so the
        // old `space.is_some()` test silently skipped them and a sleeping
        // thread (nanosleep in an app worker) never resumed. A slot is
        // wakeable when it owns a space or when it is a thread of a group.
        let wakeable = self
            .slot(pid)
            .is_some_and(|slot| (slot.space.is_some() || slot.tgid != pid) && slot.blocked.is_some());
        if wakeable {
            if let Some(slot) = self.slot_mut(pid) {
                slot.blocked = None;
            }
            if let Some(process) = self.system.table.get_mut(pid) {
                if !process.is_zombie() {
                    process.state = proc::State::Ready;
                }
            }
            self.system.sched.unblock(pid);
        }
    }

    /// Remember the original syscall arguments before dispatch/blocking.
    pub fn set_saved_args(&mut self, pid: proc::Pid, args: [u64; 6]) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.saved_args = Some(args);
        }
    }

    /// Restore x0..x5 before re-executing a rewound syscall.
    pub fn restore_saved_args(&mut self, pid: proc::Pid, context: &mut UserContext) {
        if let Some(args) = self.slot_mut(pid).and_then(|slot| slot.saved_args.take()) {
            context.regs[..6].copy_from_slice(&args);
        }
    }

    /// Park a process for `deadline_ms` (absolute). The deadline stays in the
    /// slot after the wake so the retried `nanosleep` can return immediately.
    pub fn block_sleep(&mut self, pid: proc::Pid, deadline_ms: u64) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.sleep_until = Some(deadline_ms);
        }
        if let Some(slot) = self.slot_mut(pid) {
            slot.blocked = Some(Block {
                reason: BlockReason::Sleep,
                deadline_ms: Some(deadline_ms),
            });
        }
        if let Some(process) = self.system.table.get_mut(pid) {
            process.state = proc::State::Blocked;
        }
        self.system.sched.block(pid);
    }

    /// On `nanosleep` re-entry: true when the previous deadline has passed.
    pub fn take_sleep_done(&mut self, pid: proc::Pid, now_ms: u64) -> bool {
        let Some(slot) = self.slot_mut(pid) else { return false; };
        if slot.sleep_until.is_some_and(|deadline| deadline <= now_ms) {
            slot.sleep_until = None;
            true
        } else {
            false
        }
    }

    /// Earliest deadline of any blocked process (0 = none).
    pub fn earliest_deadline(&self) -> Option<u64> {
        self.slots.iter().filter_map(|slot| slot.blocked.and_then(|b| b.deadline_ms)).min()
    }

    /// Wake every process whose block deadline has passed.
    pub fn wake_expired(&mut self, now_ms: u64) {
        let mut expired = Vec::new();
        for slot in &self.slots {
            if let Some(block) = slot.blocked {
                if block.deadline_ms.is_some_and(|deadline| deadline <= now_ms) {
                    expired.push(slot.pid);
                }
            }
        }
        for pid in expired {
            let reason = self.slot(pid).and_then(|slot| slot.blocked).map(|b| b.reason);
            let futex = matches!(reason, Some(BlockReason::Futex { .. }));
            let socket = matches!(reason, Some(BlockReason::Socket { .. }));
            if futex {
                // FUTEX_WAIT timed out: resume with `-ETIMEDOUT`.
                if let Some(slot) = self.slot_mut(pid) {
                    slot.blocked = None;
                    slot.context.regs[0] = Errno::Timer.neg() as u64;
                }
                if let Some(process) = self.system.table.get_mut(pid) {
                    if !process.is_zombie() {
                        process.state = proc::State::Ready;
                    }
                }
                self.system.sched.unblock(pid);
            } else if socket {
                // Blocking socket read deadline: wake and retry the (already
                // rewound) syscall. `poll_net` has processed RX in the
                // meantime; returning EAGAIN here made wget give up even
                // though the response was queued.
                if let Some(slot) = self.slot_mut(pid) {
                    slot.blocked = None;
                }
                if let Some(process) = self.system.table.get_mut(pid) {
                    if !process.is_zombie() {
                        process.state = proc::State::Ready;
                    }
                }
                self.system.sched.unblock(pid);
            } else {
                self.wake(pid);
            }
        }
    }

    /// Next process to run (round-robin); also wakes timed-out processes first.
    ///
    /// Returns `None` when nothing is runnable.
    pub fn next_runnable(&mut self) -> Option<proc::Pid> {
        loop {
            let pid = self.system.sched.next()?;
            let runnable = self.slot(pid).is_some_and(|slot| {
                slot.space.is_some() && slot.blocked.is_none()
            });
            if runnable {
                return Some(pid);
            }
        }
    }

    /// Number of processes waiting in the run queue.
    pub fn queue_len(&self) -> usize {
        self.system.sched.runnable().len()
    }

    /// `true` once PID 1 has exited (the kernel then returns to its console).
    pub fn init_finished(&self) -> bool {
        self.system
            .table
            .get(proc::PID_INIT)
            .map_or(true, |process| process.is_zombie())
    }

    /// `true` while at least one process could still run (excluding zombies).
    pub fn has_live_processes(&self) -> bool {
        self.system
            .table
            .iter()
            .any(|process| process.pid != proc::PID_IDLE && !process.is_zombie())
    }

    /// Create a thread (`clone` with `CLONE_THREAD`): same thread group and
    /// address space as `parent`, own TID and EL0 context.
    pub fn thread_clone(
        &mut self,
        parent: proc::Pid,
        flags: u64,
        tls: u64,
        stack: u64,
        clear_child_tid: u64,
        context: UserContext,
    ) -> Result<proc::Pid, Errno> {
        let child = proc::fork_process(&mut self.system.table, parent, flags, stack, tls)?;
        let (tgid, brk, mmap_hint, cwd) = {
            let slot = self.slot(parent).ok_or(Errno::Srch)?;
            (slot.tgid, slot.brk, slot.mmap_hint, slot.cwd.clone())
        };
        self.slots.push(Slot {
            pid: child,
            tgid,
            space: None,
            context,
            brk,
            mmap_hint,
            blocked: None,
            sleep_until: None,
            saved_args: None,
            clear_child_tid,
            cwd,
        });
        self.system.sched.spawn(child);
        Ok(child)
    }

    /// Working directory of a process.
    pub fn cwd(&self, pid: proc::Pid) -> &str {
        self.slot(pid).map_or("/", |slot| slot.cwd.as_str())
    }

    /// Set the working directory (`chdir`).
    pub fn set_cwd(&mut self, pid: proc::Pid, cwd: String) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.cwd = cwd;
        }
    }

    /// Resolve `path` against the process' working directory.
    ///
    /// Absolute paths are returned unchanged; `.`/`..` segments are folded so
    /// `getcwd` stays canonical.
    pub fn resolve_path(&self, pid: proc::Pid, path: &str) -> String {
        let joined = if path.starts_with('/') {
            String::from(path)
        } else {
            let cwd = self.cwd(pid);
            if cwd == "/" {
                alloc::format!("/{path}")
            } else {
                alloc::format!("{cwd}/{path}")
            }
        };
        let mut parts: Vec<&str> = Vec::new();
        for part in joined.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        if parts.is_empty() {
            return String::from("/");
        }
        let mut resolved = String::new();
        for part in parts {
            resolved.push('/');
            resolved.push_str(part);
        }
        resolved
    }

    /// Thread-group id of a process (`getpid`).
    pub fn tgid_of(&self, pid: proc::Pid) -> proc::Pid {
        self.slot(pid).map_or(pid, |slot| slot.tgid)
    }

    /// `(tgid, clear_child_tid)` of a process, for thread-exit bookkeeping.
    pub fn thread_info(&self, pid: proc::Pid) -> Option<(proc::Pid, u64)> {
        self.slot(pid)
            .map(|slot| (slot.tgid, slot.clear_child_tid))
    }

    /// Remove a thread from the table after its exit (no zombie, no `wait4`).
    pub fn detach_thread(&mut self, pid: proc::Pid) {
        self.system.sched.remove(pid);
        if let Some(index) = self.slots.iter().position(|slot| slot.pid == pid) {
            self.slots.remove(index);
        }
        let _ = self.system.table.remove(pid);
    }

    /// Park the current thread on a futex address.
    pub fn block_futex(
        &mut self,
        pid: proc::Pid,
        addr: u64,
        private: bool,
        deadline_ms: Option<u64>,
    ) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.blocked = Some(Block {
                reason: BlockReason::Futex { addr, private },
                deadline_ms,
            });
            // FUTEX_WAIT returns 0 when woken normally.
            slot.context.regs[0] = 0;
        }
        if let Some(process) = self.system.table.get_mut(pid) {
            process.state = proc::State::Blocked;
        }
        self.system.sched.block(pid);
        self.block_requested = true;
    }

    /// Wake up to `max` waiters on `addr`; returns the number woken.
    pub fn wake_futex(&mut self, addr: u64, max: usize, private: bool, tgid: proc::Pid) -> usize {
        let mut woken = 0usize;
        let mut targets = Vec::new();
        for slot in &self.slots {
            if woken >= max.max(1) {
                break;
            }
            let Some(block) = slot.blocked else {
                continue;
            };
            let BlockReason::Futex {
                addr: waiting,
                private: waiter_private,
            } = block.reason
            else {
                continue;
            };
            if waiting != addr || (private && waiter_private && slot.tgid != tgid) {
                continue;
            }
            targets.push(slot.pid);
            woken += 1;
        }
        for pid in targets {
            if let Some(slot) = self.slot_mut(pid) {
                slot.blocked = None;
                slot.context.regs[0] = 0;
            }
            if let Some(process) = self.system.table.get_mut(pid) {
                if !process.is_zombie() {
                    process.state = proc::State::Ready;
                }
            }
            self.system.sched.unblock(pid);
        }
        woken
    }

    /// Park a process on a socket read until the peer sends (or the deadline).
    pub fn block_socket(&mut self, pid: proc::Pid, fd: i32, deadline_ms: Option<u64>) {
        if let Some(slot) = self.slot_mut(pid) {
            slot.blocked = Some(Block {
                reason: BlockReason::Socket { fd },
                deadline_ms,
            });
            // The EL0 frame points *after* the SVC; retry the syscall after
            // the wake so it can return the queued data (and not the old fd).
        }
        if let Some(process) = self.system.table.get_mut(pid) {
            process.state = proc::State::Blocked;
        }
        self.system.sched.block(pid);
        // Socket waits retry the syscall on resume (PC is rewound by
        // `run_child`), so no `block_requested` here.
    }

    /// Wake every process waiting on a socket (a peer wrote something).
    ///
    /// The retried `recvmsg` sees the queued data; a `poll` re-checks readiness.
    pub fn wake_socket(&mut self) -> usize {
        let mut targets = Vec::new();
        for slot in &self.slots {
            if slot
                .blocked
                .is_some_and(|block| matches!(block.reason, BlockReason::Socket { .. }))
            {
                targets.push(slot.pid);
            }
        }
        for pid in &targets {
            if let Some(slot) = self.slot_mut(*pid) {
                slot.blocked = None;
            }
            if let Some(process) = self.system.table.get_mut(*pid) {
                if !process.is_zombie() {
                    process.state = proc::State::Ready;
                }
            }
            self.system.sched.unblock(*pid);
        }
        targets.len()
    }

    /// Did the last syscall park the process?
    pub fn take_block_request(&mut self) -> bool {
        let requested = self.block_requested;
        self.block_requested = false;
        requested
    }

    /// Log the futex operations at most once per second.
    pub fn log_futex(&mut self, message: core::fmt::Arguments<'_>) {
        let now = crate::timer::now_ms();
        if now.saturating_sub(self.futex_log_ms) >= 1000 {
            self.futex_log_ms = now;
            rkos_log::write(message);
            rkos_log::writeln(format_args!(""));
        }
    }

    /// Is `pid` still a live process (exists and is not a zombie)?
    ///
    /// Backs `kill(pid, 0)`, the desktop's crash sweep for surface clients
    /// whose PID came from `HELLO` (they are not necessarily DE children).
    pub fn is_alive(&self, pid: proc::Pid) -> bool {
        self.system
            .table
            .get(pid)
            .is_some_and(|process| !process.is_zombie())
    }

    /// Record that PID 1 requested a userland soft restart.
    pub fn request_userland_restart(&mut self) {
        self.userland_restart = true;
    }

    /// Take the pending restart request.
    pub fn take_userland_restart(&mut self) -> bool {
        core::mem::take(&mut self.userland_restart)
    }

    /// Tear down every user process of the current generation.
    ///
    /// Destroys all address spaces (including blocked, half-started and zombie
    /// processes and thread groups), drops the process table and returns the
    /// service to the post-boot state, so PID 1 can be allocated again for the
    /// fresh `/system/start`. Descriptors and shared memory are reset by the
    /// caller (`FileTableState::reset_user_fds` + `rkos_vfs::reset_shm_arena`).
    pub fn shutdown_all(&mut self) {
        let count = self.slots.len();
        for slot in self.slots.drain(..) {
            // A thread shares its leader's space; only one slot owns it.
            if let Some(mut space) = slot.space {
                space.destroy();
            }
        }
        // The process table belongs to the old generation; a fresh boot table
        // has only PID 0 (idle) and PID 1 (init) and no zombies.
        self.system = proc::System::boot();
        self.last_scheduled = None;
        self.block_requested = false;
        self.futex_log_ms = 0;
        self.userland_restart = false;
        rkos_log::logln!("proc: userland restart freed {count} process slots");
    }

    /// The [`ProcessApi`] adapter handed to the syscall table.
    pub fn process_api(&mut self, pid: proc::Pid) -> KernelProcess<'_> {
        KernelProcess {
            service: self,
            pid,
        }
    }

    fn slot(&self, pid: proc::Pid) -> Option<&Slot> {
        self.slots.iter().find(|slot| slot.pid == pid)
    }

    fn slot_mut(&mut self, pid: proc::Pid) -> Option<&mut Slot> {
        self.slots.iter_mut().find(|slot| slot.pid == pid)
    }
}

impl Default for ProcessService {
    fn default() -> Self {
        Self::new()
    }
}

/// `ProcessApi` implementation over [`rkos_proc::System`].
///
/// `fork`, `execve` and `wait4` need the active [`UserSpace`], the EL0 frame
/// and a way to re-enter the runner; the trait does not expose any of those, so
/// the kernel's syscall handler performs the runner-side part and calls the same
/// [`ProcessService`] methods (`fork_child`, `reap`, ...). The trait methods
/// here keep the bookkeeping API honest for other callers and report `ENOSYS`
/// instead of pretending.
pub struct KernelProcess<'a> {
    service: &'a mut ProcessService,
    pid: proc::Pid,
}

impl<'a> KernelProcess<'a> {
    /// The process' PID.
    pub fn pid(&self) -> proc::Pid {
        self.pid
    }

    /// The process' parent PID (0 for init).
    pub fn ppid(&self) -> proc::Pid {
        self.service
            .system
            .table
            .get(self.pid)
            .map_or(0, |process| process.ppid)
    }
}

impl ProcessApi for KernelProcess<'_> {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn ppid(&self) -> u32 {
        KernelProcess::ppid(self)
    }

    fn tgid(&self) -> u32 {
        self.service.tgid_of(self.pid)
    }

    fn exit(&mut self, code: i32) -> ! {
        // The runner intercepts `exit`/`exit_group` and records the status when
        // `run_until_exit` returns; this path is the direct request.
        rkos_usermode::entry::exit_current(code)
    }

    fn exit_group(&mut self, code: i32) -> ! {
        rkos_usermode::entry::exit_current(code)
    }

    fn yield_now(&mut self) {
        // Cooperative model: no other process can run inside this EL0 slice.
        core::hint::spin_loop();
    }

    fn net_ping(&mut self, ip: [u8; 4], timeout_ms: u64) -> Result<u64, Errno> {
        let target = rkos_net::Ipv4Address::new(ip[0], ip[1], ip[2], ip[3]);
        let timeout = timeout_ms.clamp(1, 60_000);
        match crate::net::ping(target, timeout) {
            Some(rtt) => {
                rkos_log::logln!(
                    "net: ping {}.{}.{}.{} ok, {} ms",
                    ip[0], ip[1], ip[2], ip[3], rtt
                );
                Ok(rtt)
            }
            None => {
                rkos_log::logln!(
                    "net: ping {}.{}.{}.{} timeout ({} ms)",
                    ip[0], ip[1], ip[2], ip[3], timeout
                );
                Err(Errno::Timer)
            }
        }
    }

    fn sleep_ms(&mut self, ms: u64) {
        crate::timer::sleep_ms(ms);
    }

    fn fork(&mut self, flags: u64, stack: u64, tls: u64) -> Result<u32, Errno> {
        let _ = (flags, stack, tls);
        // See the type docs: the kernel handler clones the address space and
        // stores the child context (`ProcessService::fork_child`).
        Err(Errno::NoSys)
    }

    fn execve(&mut self, path: &str, argv: &[&str], envp: &[&str]) -> Result<(), Errno> {
        let _ = (path, argv, envp);
        Err(Errno::NoSys)
    }

    fn wait4(&mut self, pid: i32, options: i32) -> Result<Option<(u32, i32)>, Errno> {
        self.service.reap(self.pid, pid, options)
    }

    fn futex_wait(
        &mut self,
        addr: u64,
        val: u32,
        private: bool,
        timeout_ms: Option<u64>,
    ) -> Result<(), Errno> {
        let deadline = timeout_ms.map(|ms| crate::timer::now_ms().saturating_add(ms));
        self.service
            .log_futex(format_args!("proc: futex wait addr={:#x} val={}", addr, val));
        self.service
            .block_futex(self.pid, addr, private, deadline);
        let _ = (private, timeout_ms);
        Ok(())
    }

    fn futex_wake(&mut self, addr: u64, max: usize, private: bool) -> Result<usize, Errno> {
        let tgid = self.service.tgid_of(self.pid);
        let woken = self.service.wake_futex(addr, max, private, tgid);
        self.service
            .log_futex(format_args!("proc: futex wake addr={:#x} n={}", addr, woken));
        Ok(woken)
    }
}
