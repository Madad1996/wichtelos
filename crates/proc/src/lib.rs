//! Process layer of the rkos Linux compatibility (`rkos-proc`).
//!
//! This crate is the bookkeeping half of process management: which processes
//! exist, how they relate, who may run next, what a signal does, and what
//! `fork`/`execve`/`wait4` change about a process. It is `no_std` + `alloc`,
//! contains no architecture code and no page-table code, and is therefore fully
//! testable on the host.
//!
//! # Modules
//!
//! | Module | Responsibility |
//! |---|---|
//! | [`table`] | [`Pid`], [`Process`], [`ProcessTable`], parent/child links, PID recycling, zombies |
//! | [`sched`] | cooperative round-robin run queue, [`ContextSwitch`] interface, block/unblock |
//! | [`signal`] | signal sets, [`Signal`], default actions, [`SignalAction`], blocked mask |
//! | [`fork`] | `clone` flags, [`AddressSpace`] interface, exit + `SIGCHLD`, `wait4` |
//! | [`exec`] | [`ExecBackend`] interface, `CLOEXEC`, exec-time signal rules |
//!
//! # Who implements what
//!
//! This crate owns the state machines; the EL0 runner owns the hardware-facing
//! half. Nothing here touches registers, page tables, user memory or file
//! descriptors.
//!
//! | Trait | Implemented by | Used for |
//! |---|---|---|
//! | [`ContextSwitch`] | EL0 runner (`crates/usermode`) | the actual register/stack switch |
//! | [`AddressSpace`] | EL0 runner | copy-on-write clone of the address space |
//! | [`ExecBackend`] | EL0 runner | ELF loading, user stack, argv/envp marshalling |
//! | [`ExecFdTable`] | VFS/runner (`crates/vfs`) | closing `O_CLOEXEC` descriptors |
//!
//! A complete context switch therefore looks like this:
//!
//! ```text
//! syscall handler (or timer tick)
//!   └─ System::schedule(&mut runner)
//!        └─ Scheduler::schedule(&mut runner)      // round-robin decision
//!             └─ runner.switch_to(next_pid)        // save old, restore new
//! ```
//!
//! # Boot: from the kernel to `/init`
//!
//! `docs/STRUCTURE.md` makes `/init` a userland process: the kernel only boots,
//! then starts `/init` with `execve`; `/init` forks `de.elf` and the apps with
//! `fork`/`clone`. This crate owns exactly that path:
//!
//! ```text
//! kernel glue                                  rkos-proc
//! ─────────────────────────────────────────────────────────────────────
//! System::boot()                    ──►  PID 0 (idle) + PID 1 (init)
//! UserSpace::new()                  ──►  the runner's first address space
//! FileTable::new()                  ──►  init's descriptor table
//! table.alloc_address_space_id()    ──►  id for that space
//! table.alloc_fd_table_id()         ──►  id for that table
//! System::attach_init(as, fd)       ──►  PID 1 ↔ space + descriptors
//! System::start_init("/init", …)    ──►  execve on PID 1 (ExecBackend)
//! loop { System::schedule(…) }      ──►  round-robin, block/unblock
//! /init: fork + execve de.elf       ──►  child gets a *new* address space
//! /init: wait4(child)               ──►  status + zombie reaping
//! System::init_exit_status()        ──►  the kernel notices /init leaving
//! ```
//!
//! A failing `start_init` (no `/init` in the initramfs, broken ELF, …) returns
//! the `Errno` and leaves PID 1 untouched, so the kernel can report
//! "no init" and halt or panic in a controlled way instead of jumping into a
//! half-loaded image. This crate never loads ELF files, never maps a
//! framebuffer and never knows what a window is — it only hands paths to the
//! runner's [`ExecBackend`].
//!
//! # Process isolation
//!
//! Every `fork`/`clone` without `CLONE_VM` gives the child a fresh
//! [`crate::table::AddressSpaceId`], and without `CLONE_FILES` a fresh
//! [`crate::table::FdTableId`]. The runner uses those ids to keep one page-table
//! tree and one descriptor table per process, so the desktop process can own the
//! framebuffer mapping while apps get their own address spaces. `execve` keeps
//! the process' ids: the new image is loaded *into* the existing process, it
//! does not create a second identity.
//!
//! # Process fields
//!
//! [`Process`] contains the fields fixed by the process-layer contract
//! (`pid`, `ppid`, `state`, `exit_code`, `pending_signals`, `fd_table_owner`,
//! `address_space_id`, `tls`, `robust_list`) plus the extra state this
//! implementation needs to be useful:
//!
//! | Extra field | Why |
//! |---|---|
//! | `stack` | initial user SP from `clone(2)`; handed to the runner |
//! | `clear_child_tid` | `CLONE_CHILD_CLEARTID` address, cleared by the runner on exit |
//! | `term_signal` | `WIFSIGNALED`/`WTERMSIG` for `wait4` |
//! | `core_dumped` | `WCOREDUMP` for `wait4` |
//! | `vfork_parent` | `CLONE_VFORK`: who to wake when the child exits/execs |
//! | `exit_signal` | low byte of the clone flags: signal sent to the parent (0 = none) |
//! | `signals` | blocked mask + dispositions (`rt_sigprocmask`/`rt_sigaction`) |
//!
//! # Limits and deliberate simplifications
//!
//! * At most [`MAX_PROCESSES`] (64) live processes; `fork` fails with `EAGAIN`.
//! * PID 0 is the idle task, PID 1 is init; `create` never hands those out.
//! * One CPU, cooperative scheduling: no preemption, no SMP, no per-CPU queues.
//! * `CLONE_THREAD` creates a task with its own PID that shares address space and
//!   file table; thread groups (`tgid`, shared exit, `tgkill` targeting) are not
//!   modelled.
//! * No `SA_NOCLDWAIT`/`SIG_IGN` auto-reaping: children always become zombies
//!   and the parent always gets `SIGCHLD` (unless `clone` asked for no signal).
//! * Signals are delivered at syscall boundaries; a custom handler stays pending
//!   until the runner builds the signal frame (`rt_sigreturn` is runner work).
//! * All storage is bounded (64 processes, 64 signals): the library never grows
//!   without a limit and contains no indexing that could panic. Allocation
//!   failures abort with the kernel's `alloc` handler, like everywhere else in
//!   `rkos`.
//! * The very first address space (for `/init`) must be built by the runner:
//!   [`AddressSpace`] can only clone an existing space, so the runner creates it
//!   and registers it through [`System::attach_init`].
//!
//! # Example
//!
//! ```
//! use rkos_proc::{wifexited, wexitstatus, System, CLONE_FILES, SIGCHLD_NUMBER, WNOHANG};
//!
//! // init (PID 1) is created and queued.
//! let mut system = System::boot();
//!
//! // init forks a child that shares the descriptor table.
//! let child = system.fork(1, u64::from(SIGCHLD_NUMBER) | CLONE_FILES, 0, 0).unwrap();
//!
//! // The child exits; the parent gets SIGCHLD and a zombie.
//! system.exit(child, 7).unwrap();
//!
//! // Reap it like wait4(WNOHANG) would.
//! let reaped = system.wait4(1, -1, WNOHANG).unwrap();
//! if let rkos_proc::WaitResult::Reaped { status, .. } = reaped {
//!     assert!(wifexited(status));
//!     assert_eq!(wexitstatus(status), 7);
//! }
//! ```
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod exec;
pub mod fork;
pub mod sched;
pub mod signal;
pub mod table;

pub use exec::{
    exec_image, has_vfork_parent, ExecBackend, ExecFdTable, ExecReport, LoadedImage, MAX_ARG_BYTES,
    MAX_ARG_STRLEN,
};
pub use fork::{
    encode_exit_status, encode_signal_status, exit_process, fork_into_space, fork_process,
    fork_with_space, send_signal, sigchld_pending, terminate_process, validate_clone_flags, wait4,
    wcoredump, wexitstatus, wifexited, wifsignaled, wtermsig, AddressSpace, ExitReport, Forked,
    WaitResult, CLONE_CHILD_CLEARTID, CLONE_CHILD_SETTID, CLONE_FILES, CLONE_FS,
    CLONE_PARENT_SETTID, CLONE_SETTLS, CLONE_SIGHAND, CLONE_THREAD, CLONE_VFORK, CLONE_VM, CSIGNAL,
    SIGCHLD_NUMBER, SUPPORTED_FLAGS, WCONTINUED, WNOHANG, WUNTRACED,
};
pub use sched::{ContextSwitch, Scheduler};
pub use signal::{
    bit_of, clear_pending, deliverable, is_pending, pending, raise, raise_number, take_pending,
    unblockable, DefaultAction, Delivery, SigSet, Signal, SignalAction, SignalState, MAX_SIG,
    MIN_SIG, NSIG, SA_NOCLDSTOP, SA_NOCLDWAIT, SA_NODEFER, SA_ONSTACK, SA_RESETHAND, SA_RESTART,
    SA_RESTORER, SA_SIGINFO, SIG_BLOCK, SIG_DFL, SIG_IGN, SIG_SETMASK, SIG_UNBLOCK,
};
pub use table::{
    AddressSpaceId, FdTableId, Pid, Process, ProcessTable, State, MAX_PROCESSES, PID_IDLE, PID_INIT,
};

/// Re-exported so downstream crates (syscalls, VFS, runner) use the same error
/// type without depending on `rkos-linux-abi` twice.
pub use rkos_linux_abi::abi::Errno;

/// Convenience glue that keeps [`ProcessTable`] and [`Scheduler`] consistent.
///
/// The syscall layer may use the two objects directly; this facade exists
/// because the interesting operations touch both: a fork must queue the child, an
/// exit must remove the PID from the run queue and wake the parent, a killed
/// process must leave the rotation.
///
/// Wake-ups are deliberately simple: a parent blocked in `wait4` is unblocked
/// when a child exits, even if it was waiting for a different child. That is a
/// spurious wake-up, not a bug — the blocked syscall re-checks [`wait4`].
pub struct System {
    /// The process table.
    pub table: ProcessTable,
    /// The cooperative scheduler.
    pub sched: Scheduler,
}

impl System {
    /// Boot a system with PID 0 (idle) and PID 1 (init); init is runnable.
    ///
    /// The idle task is *not* put on the run queue: it is the fallback the runner
    /// enters when [`System::schedule`] returns `None`.
    pub fn boot() -> Self {
        let mut table = ProcessTable::bootstrap();
        let mut sched = Scheduler::new();
        sched.spawn(PID_INIT);
        if let Some(init) = table.get_mut(PID_INIT) {
            init.state = State::Ready;
        }
        Self { table, sched }
    }

    /// Attach the address space and the file-descriptor table PID 1 needs
    /// before `/init` can be loaded.
    ///
    /// The runner creates the very first address space itself (`UserSpace::new`
    /// in `crates/usermode`; [`AddressSpace`] can only clone an existing space)
    /// and the VFS creates init's descriptor table. Both get their id from
    /// [`ProcessTable::alloc_address_space_id`] /
    /// [`ProcessTable::alloc_fd_table_id`] and are registered here, so
    /// `getpid()`/syscalls and the later `fork` of `de.elf` see a consistent
    /// process. `0` means "not assigned yet" and stays valid.
    pub fn attach_init(
        &mut self,
        address_space_id: AddressSpaceId,
        fd_table_owner: FdTableId,
    ) -> Result<(), Errno> {
        let init = self.table.get_mut(PID_INIT).ok_or(Errno::Srch)?;
        if init.is_zombie() {
            return Err(Errno::Srch);
        }
        init.address_space_id = address_space_id;
        init.fd_table_owner = fd_table_owner;
        Ok(())
    }

    /// Load `/init` (or `path`) into PID 1 — the last step of the boot path.
    ///
    /// This is `execve` on the init process: the image comes from the
    /// [`ExecBackend`] (VFS + ELF loader), the address space and the descriptor
    /// table stay the ones attached with [`System::attach_init`], and PID 1 is
    /// runnable afterwards. On failure the init process is unchanged and the
    /// error is returned unchanged (`ENOENT` for a missing `/init`, `ENOEXEC`
    /// for a file that is not a usable ELF, …): the kernel can report the error
    /// and halt instead of starting a half-loaded init.
    ///
    /// `argv`/`envp` are passed through to the backend; for a BusyBox `/init`
    /// the caller may need `argv[0] = "sh"` (see `docs/LINUX-ABI.md`).
    pub fn start_init(
        &mut self,
        path: &str,
        argv: &[&str],
        envp: &[&str],
        backend: &mut dyn ExecBackend,
        fds: Option<&mut dyn ExecFdTable>,
    ) -> Result<ExecReport, Errno> {
        if self.sched.is_blocked(PID_INIT) {
            self.wake(PID_INIT);
        }
        if !self.sched.is_runnable(PID_INIT) {
            self.sched.spawn(PID_INIT);
        }
        self.exec(PID_INIT, path, argv, envp, backend, fds)
    }

    /// The wait status of `/init` once it has exited, `None` while it runs.
    ///
    /// `docs/STRUCTURE.md` gives the kernel no UI, but it still has to react
    /// when `/init` (the whole userland) dies. The kernel loop checks this after
    /// [`System::schedule`] and then decides to halt, reboot or log; reaping the
    /// zombie stays with [`System::reap`] / `wait4`.
    pub fn init_exit_status(&self) -> Option<i32> {
        self.table
            .get(PID_INIT)
            .filter(|init| init.is_zombie())
            .map(|init| init.wait_status())
    }

    /// `clone(2)`/`fork(2)`: create the child and queue it.
    ///
    /// With `CLONE_VFORK` the parent is blocked until the child exits or
    /// `execve`s (see [`System::exit`] and [`System::exec`]).
    pub fn fork(&mut self, parent: Pid, flags: u64, stack: u64, tls: u64) -> Result<Pid, Errno> {
        let pid = fork_process(&mut self.table, parent, flags, stack, tls)?;
        self.sched.spawn(pid);
        if flags & CLONE_VFORK != 0 {
            self.block(parent);
        }
        Ok(pid)
    }

    /// `exit`/`exit_group`: turn the process into a zombie, wake the parent and
    /// take it out of the run queue.
    pub fn exit(&mut self, pid: Pid, code: i32) -> Result<ExitReport, Errno> {
        let report = exit_process(&mut self.table, pid, code)?;
        self.finish_exit(&report);
        Ok(report)
    }

    /// Kill a process with `signal` and apply the default action immediately.
    ///
    /// * `SIG_IGN` and ignored-by-default signals are dropped,
    /// * a custom handler leaves the signal pending (the runner builds the
    ///   signal frame before returning to EL0),
    /// * a blocked signal stays pending,
    /// * `SIGKILL`/fatal signals terminate, `SIGSTOP` stops, `SIGCONT` resumes.
    ///
    /// `ESRCH` for an unknown PID. A zombie accepts the signal and drops it
    /// (Linux behaviour: the task still exists, it just never runs again).
    pub fn kill(&mut self, pid: Pid, signal: Signal) -> Result<(), Errno> {
        let (blocked, delivery) = {
            let proc = self.table.get(pid).ok_or(Errno::Srch)?;
            if proc.is_zombie() {
                return Ok(());
            }
            (
                proc.signals.is_blocked(signal),
                proc.signals.classify(signal),
            )
        };
        if let Some(proc) = self.table.get_mut(pid) {
            proc.raise_signal(signal);
        }
        if blocked {
            return Ok(());
        }
        match delivery {
            Delivery::Ignore => {
                self.clear_pending(pid, signal);
                Ok(())
            }
            // The runner delivers the handler; keep the signal pending for it.
            Delivery::Handler(_) => Ok(()),
            Delivery::Default(action) => match action {
                DefaultAction::Ignore => {
                    self.clear_pending(pid, signal);
                    Ok(())
                }
                DefaultAction::Terminate | DefaultAction::Core => {
                    self.clear_pending(pid, signal);
                    let report = terminate_process(&mut self.table, pid, signal)?;
                    self.finish_exit(&report);
                    Ok(())
                }
                DefaultAction::Stop => {
                    self.clear_pending(pid, signal);
                    let _ = self.block(pid);
                    if let Some(proc) = self.table.get_mut(pid) {
                        proc.state = State::Stopped;
                    }
                    Ok(())
                }
                DefaultAction::Continue => {
                    self.clear_pending(pid, signal);
                    let _ = self.unblock(pid);
                    Ok(())
                }
            },
        }
    }

    /// `wait4`. Blocks the caller (via the scheduler) when `WNOHANG` is not set
    /// and the child has not exited yet; returns
    /// [`WaitResult::WouldBlock`] so the syscall layer can retry.
    pub fn wait4(&mut self, parent: Pid, pid: i32, options: i32) -> Result<WaitResult, Errno> {
        let result = wait4(&mut self.table, parent, pid, options)?;
        if result == WaitResult::WouldBlock && options & WNOHANG == 0 {
            let _ = self.block(parent);
        }
        Ok(result)
    }

    /// `execve`; on success a `CLONE_VFORK` parent is woken.
    pub fn exec(
        &mut self,
        pid: Pid,
        path: &str,
        argv: &[&str],
        envp: &[&str],
        backend: &mut dyn ExecBackend,
        fds: Option<&mut dyn ExecFdTable>,
    ) -> Result<ExecReport, Errno> {
        let report = exec_image(&mut self.table, pid, path, argv, envp, backend, fds)?;
        if let Some(parent) = report.wake_vfork {
            self.wake(parent);
        }
        let running = self.sched.current() == Some(pid);
        if let Some(proc) = self.table.get_mut(pid) {
            proc.state = if running {
                State::Running
            } else {
                State::Ready
            };
        }
        Ok(report)
    }

    /// Dispatch the next process and mirror the result into the table states.
    ///
    /// `None` means "nothing runnable": run the idle task (PID 0) or halt.
    pub fn schedule(&mut self, ctx: &mut dyn ContextSwitch) -> Option<Pid> {
        let next = self.sched.schedule(ctx);
        self.sched.set_state(&mut self.table);
        next
    }

    /// Block a process and mark it `Blocked` in the table.
    pub fn block(&mut self, pid: Pid) -> bool {
        let changed = self.sched.block(pid);
        if let Some(proc) = self.table.get_mut(pid) {
            if proc.state != State::Zombie {
                proc.state = State::Blocked;
            }
        }
        changed
    }

    /// Unblock a process and mark it `Ready` in the table.
    pub fn unblock(&mut self, pid: Pid) -> bool {
        self.wake(pid)
    }

    /// Reap every zombie and take the PIDs out of the scheduler.
    pub fn reap(&mut self) -> alloc::vec::Vec<(Pid, i32)> {
        let reaped = self.table.reap_zombies();
        for (pid, _) in &reaped {
            self.sched.remove(*pid);
        }
        reaped
    }

    fn finish_exit(&mut self, report: &ExitReport) {
        self.sched.remove(report.pid);
        if let Some(parent) = report.parent {
            self.wake(parent);
        }
        if let Some(wake) = report.wake_vfork {
            self.wake(wake);
        }
    }

    /// Make a blocked process runnable again and mirror that into the table.
    fn wake(&mut self, pid: Pid) -> bool {
        let changed = self.sched.unblock(pid);
        if changed {
            if let Some(proc) = self.table.get_mut(pid) {
                if proc.state != State::Zombie {
                    proc.state = State::Ready;
                }
            }
        }
        changed
    }

    fn clear_pending(&mut self, pid: Pid, signal: Signal) {
        if let Some(proc) = self.table.get_mut(pid) {
            clear_pending(&mut proc.pending_signals, signal);
        }
    }
}
