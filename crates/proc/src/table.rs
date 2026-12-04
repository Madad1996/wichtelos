//! The process table: PIDs, parent/child links, states, zombies and the
//! bookkeeping Linux keeps in `task_struct`.
//!
//! The table is the single source of truth for *which* processes exist. It does
//! not schedule them (see [`crate::sched`]), it does not own their memory, their
//! file descriptors or their page tables; it only stores the small identifiers
//! that tie a process to those objects ([`FdTableId`], [`AddressSpaceId`]).
//! That is what keeps this crate independent of the MMU, the VFS and the EL0
//! runner.
//!
//! Limits: at most [`MAX_PROCESSES`] live entries. PIDs `0` (idle) and `1`
//! (init) are reserved and are never handed out by [`ProcessTable::create`];
//! every other PID is recycled after a process has been removed.
use alloc::vec::Vec;
use rkos_linux_abi::abi::Errno;

use crate::signal::{SigSet, Signal, SignalState};

/// A process identifier.
pub type Pid = u32;

/// Identity of a file-descriptor table.
///
/// Two processes with the same value share their descriptors (`CLONE_FILES`).
/// `0` means "not assigned yet"; the runner/VFS assigns the actual table.
pub type FdTableId = u64;

/// Identity of a virtual address space.
///
/// Two processes with the same value run on the same page tables (`CLONE_VM`).
/// `0` means "not assigned yet"; the runner owns the concrete page tables.
pub type AddressSpaceId = u64;

/// The idle task. Runs when nothing else is runnable; never scheduled by the
/// cooperative scheduler itself.
pub const PID_IDLE: Pid = 0;

/// The init task. Parent of every orphan.
pub const PID_INIT: Pid = 1;

/// Hard upper bound of live processes in a [`ProcessTable`].
pub const MAX_PROCESSES: usize = 64;

/// Scheduling state of a process.
///
/// `Ready` and `Running` are the runnable states; `Blocked` and `Stopped` are
/// not runnable (the scheduler must not pick them); `Zombie` only waits for its
/// parent to reap it with `wait4`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Runnable and on the run queue.
    Ready,
    /// Currently executing.
    Running,
    /// Waiting for an event; on no run queue.
    Blocked,
    /// Stopped by `SIGSTOP`; on no run queue, resumes on `SIGCONT`.
    Stopped,
    /// Exited, waiting for `wait4`.
    Zombie,
}

impl State {
    /// `true` for `Ready` and `Running`.
    pub const fn is_runnable(self) -> bool {
        matches!(self, State::Ready | State::Running)
    }

    /// `true` for `Zombie`.
    pub const fn is_zombie(self) -> bool {
        matches!(self, State::Zombie)
    }

    /// `true` for `Blocked` and `Stopped`.
    pub const fn is_blocked(self) -> bool {
        matches!(self, State::Blocked | State::Stopped)
    }
}

/// One process (Linux `task_struct` minus the parts owned by other crates).
///
/// The fields up to and including `robust_list` are the ones the process layer
/// contract fixes. The fields after the "extra" marker are additional state this
/// implementation needs; they are documented as such in the crate docs.
#[derive(Clone, Debug)]
pub struct Process {
    /// Thread id (`gettid`).
    pub pid: Pid,
    /// Thread-group id: the PID of the group leader (`getpid`); equal to `pid`
    /// for ordinary processes.
    pub tgid: Pid,
    /// Parent process id; `PID_INIT` after the real parent exited.
    pub ppid: Pid,
    /// Scheduling state.
    pub state: State,
    /// Raw exit code of a normal `exit`/`exit_group`; only meaningful when
    /// `term_signal` is `None`.
    pub exit_code: i32,
    /// Pending signals (`rt_sigpending` / delivery set).
    pub pending_signals: SigSet,
    /// Shared file-descriptor table (`CLONE_FILES`).
    pub fd_table_owner: FdTableId,
    /// Shared address space (`CLONE_VM`).
    pub address_space_id: AddressSpaceId,
    /// Value of `TPIDR_EL0` (`CLONE_SETTLS`); `0` after `execve`.
    pub tls: u64,
    /// Address of the robust futex list (`set_robust_list`); `0` after `execve`.
    pub robust_list: u64,

    // --- extra state (see the crate docs) -----------------------------------
    /// Initial user stack pointer from `clone(2)`; `0` means "same as parent".
    /// The runner passes this to its context switch; the table only records it.
    pub stack: u64,
    /// Address the kernel must clear (and futex-wake) when the process exits
    /// (`CLONE_CHILD_CLEARTID`); `0` means "none".
    pub clear_child_tid: u64,
    /// Signal that terminated the process; `None` for a normal exit.
    pub term_signal: Option<Signal>,
    /// `true` when the terminating signal dumped core.
    pub core_dumped: bool,
    /// `CLONE_VFORK` parent that must be woken when this process exits or
    /// `execve`s; `None` for an ordinary child.
    pub vfork_parent: Option<Pid>,
    /// Signal sent to the parent on exit (low byte of the `clone` flags);
    /// `SIGCHLD` (17) by default, `0` means "send nothing".
    pub exit_signal: u8,
    /// Blocked mask and dispositions.
    pub signals: SignalState,
}

impl Process {
    /// A fresh, runnable process with no resources attached.
    pub fn new(pid: Pid, ppid: Pid) -> Self {
        Self {
            pid,
            tgid: pid,
            ppid,
            state: State::Ready,
            exit_code: 0,
            pending_signals: 0,
            fd_table_owner: 0,
            address_space_id: 0,
            tls: 0,
            robust_list: 0,
            stack: 0,
            clear_child_tid: 0,
            term_signal: None,
            core_dumped: false,
            vfork_parent: None,
            exit_signal: Signal::SigChld.number() as u8,
            signals: SignalState::new(),
        }
    }

    /// `true` when the process has exited and only waits for `wait4`.
    pub const fn is_zombie(&self) -> bool {
        self.state.is_zombie()
    }

    /// `true` when the scheduler may run this process.
    pub const fn is_runnable(&self) -> bool {
        self.state.is_runnable()
    }

    /// The lowest-numbered pending signal, as a Linux signal number.
    pub fn pending_signal(&self) -> Option<u64> {
        crate::signal::pending(self.pending_signals)
    }

    /// Make `signal` pending. Returns `true` when it was not pending before.
    pub fn raise_signal(&mut self, signal: Signal) -> bool {
        crate::signal::raise(&mut self.pending_signals, signal)
    }

    /// Take the lowest-numbered pending signal.
    pub fn take_pending_signal(&mut self) -> Option<u64> {
        crate::signal::take_pending(&mut self.pending_signals)
    }

    /// The wait status `wait4` reports for this (zombie) process, encoded the
    /// way Linux encodes it: `status >> 8` for a normal exit, the signal number
    /// (plus `0x80` for a core dump) when a signal killed it.
    pub fn wait_status(&self) -> i32 {
        match self.term_signal {
            Some(signal) => {
                crate::fork::encode_signal_status(signal.number() as u8, self.core_dumped)
            }
            None => crate::fork::encode_exit_status(self.exit_code),
        }
    }
}

/// A fixed-capacity table of [`Process`] records.
///
/// Entries live in fixed slots; the PID is *not* the slot index, because PIDs
/// are recycled after a process is removed while slot occupancy changes
/// independently.
#[derive(Clone, Debug)]
pub struct ProcessTable {
    slots: Vec<Option<Process>>,
    free_pids: Vec<Pid>,
    next_pid: Pid,
    next_id: u64,
}

impl ProcessTable {
    /// An empty table. PIDs start at `2`; `0` and `1` only appear through
    /// [`ProcessTable::bootstrap`] or [`ProcessTable::create_pid`].
    pub fn new() -> Self {
        let mut slots = Vec::with_capacity(MAX_PROCESSES);
        for _ in 0..MAX_PROCESSES {
            slots.push(None);
        }
        Self {
            slots,
            free_pids: Vec::new(),
            next_pid: PID_INIT + 1,
            next_id: 1,
        }
    }

    /// A table with the two kernel tasks: PID 0 (idle) and PID 1 (init).
    ///
    /// The idle task is its own parent, init's parent is the idle task.
    pub fn bootstrap() -> Self {
        let mut table = Self::new();
        // Both creations can only fail when the table is already full, which is
        // impossible here; a failure leaves the table empty instead of
        // panicking.
        if table.create_pid(PID_IDLE, PID_IDLE).is_ok() {
            let _ = table.create_pid(PID_INIT, PID_IDLE);
        }
        table
    }

    /// Create a child of `parent` with the next free PID.
    ///
    /// Fails with `ESRCH` when the parent does not exist and with `EAGAIN` when
    /// the table is full (Linux reports `EAGAIN` on the process limit too).
    pub fn create(&mut self, parent: Pid) -> Result<Pid, Errno> {
        if self.get(parent).is_none() {
            return Err(Errno::Srch);
        }
        if self.free_slot().is_none() {
            return Err(Errno::Again);
        }
        let pid = self.alloc_pid()?;
        match self.insert(pid, parent) {
            Some(_) => Ok(pid),
            None => Err(Errno::Again),
        }
    }

    /// Create a process with an explicit PID (bootstrap and tests only).
    ///
    /// `EEXIST` when the PID is in use, `EAGAIN` when the table is full.
    pub fn create_pid(&mut self, pid: Pid, parent: Pid) -> Result<Pid, Errno> {
        if self.get(pid).is_some() {
            return Err(Errno::Exists);
        }
        if self.free_slot().is_none() {
            return Err(Errno::Again);
        }
        match self.insert(pid, parent) {
            Some(_) => Ok(pid),
            None => Err(Errno::Again),
        }
    }

    /// Look up a process.
    pub fn get(&self, pid: Pid) -> Option<&Process> {
        self.slots.iter().flatten().find(|proc| proc.pid == pid)
    }

    /// Look up a process for modification.
    pub fn get_mut(&mut self, pid: Pid) -> Option<&mut Process> {
        self.slots.iter_mut().flatten().find(|proc| proc.pid == pid)
    }

    /// Remove a process and recycle its PID.
    ///
    /// Orphans are reparented to init (or idle) *before* the record vanishes, so
    /// no process is ever left pointing at a missing parent. Removing a live
    /// (non-zombie) process is allowed but leaks the resources the runner owns;
    /// normal exit paths first turn the process into a zombie.
    pub fn remove(&mut self, pid: Pid) -> Option<Process> {
        let index = self.slot_of(pid)?;
        if let Some(target) = self.reparent_target(pid) {
            let _ = self.reparent_children(pid, target);
        }
        let slot = self.slots.get_mut(index)?;
        let proc = slot.take()?;
        self.free_pids.push(pid);
        Some(proc)
    }

    /// All PIDs whose `ppid` is `parent`, ascending.
    pub fn children_of(&self, parent: Pid) -> Vec<Pid> {
        let mut children: Vec<Pid> = self
            .slots
            .iter()
            .flatten()
            .filter(|proc| proc.ppid == parent)
            .map(|proc| proc.pid)
            .collect();
        children.sort_unstable();
        children
    }

    /// All zombies, ascending. Their status is available through
    /// [`Process::wait_status`].
    pub fn zombies(&self) -> Vec<Pid> {
        let mut zombies: Vec<Pid> = self
            .slots
            .iter()
            .flatten()
            .filter(|proc| proc.is_zombie())
            .map(|proc| proc.pid)
            .collect();
        zombies.sort_unstable();
        zombies
    }

    /// Reap every zombie and return `(pid, wait status)` pairs, ascending.
    ///
    /// This is the "reap everything" helper for shutdown and for a supervisor
    /// that does not care which parent a zombie belonged to; `wait4` (in
    /// [`crate::fork`]) is the per-parent variant.
    pub fn reap_zombies(&mut self) -> Vec<(Pid, i32)> {
        let mut reaped = Vec::new();
        for pid in self.zombies() {
            let status = self.get(pid).map(Process::wait_status).unwrap_or(0);
            if self.remove(pid).is_some() {
                reaped.push((pid, status));
            }
        }
        reaped
    }

    /// Move every child of `from` to `to`; returns the moved PIDs, ascending.
    ///
    /// The caller is responsible for `to` existing; the function does not panic
    /// when it does not.
    pub fn reparent_children(&mut self, from: Pid, to: Pid) -> Vec<Pid> {
        let mut moved = Vec::new();
        if from == to {
            return moved;
        }
        for slot in self.slots.iter_mut().flatten() {
            if slot.ppid == from && slot.pid != to {
                slot.ppid = to;
                moved.push(slot.pid);
            }
        }
        moved.sort_unstable();
        moved
    }

    /// Overwrite the scheduling state of a process. Returns `false` when the PID
    /// is unknown.
    pub fn set_state(&mut self, pid: Pid, state: State) -> bool {
        match self.get_mut(pid) {
            Some(proc) => {
                proc.state = state;
                true
            }
            None => false,
        }
    }

    /// Number of live entries (zombies included).
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// `true` when the table has no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Iterate over all live processes (slot order).
    pub fn iter(&self) -> impl Iterator<Item = &Process> {
        self.slots.iter().flatten()
    }

    /// Allocate an identifier for a shared object (file table, address space).
    ///
    /// Identifiers are never reused, so a stale `AddressSpaceId` cannot alias a
    /// newer space.
    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Allocate a fresh address-space identifier.
    pub fn alloc_address_space_id(&mut self) -> AddressSpaceId {
        self.alloc_id()
    }

    /// Allocate a fresh file-descriptor-table identifier.
    pub fn alloc_fd_table_id(&mut self) -> FdTableId {
        self.alloc_id()
    }

    fn slot_of(&self, pid: Pid) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.as_ref().map(|proc| proc.pid) == Some(pid))
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|slot| slot.is_none())
    }

    fn insert(&mut self, pid: Pid, parent: Pid) -> Option<&mut Process> {
        let index = self.free_slot()?;
        let slot = self.slots.get_mut(index)?;
        *slot = Some(Process::new(pid, parent));
        slot.as_mut()
    }

    /// Next PID: recycled PIDs first (LIFO), then a monotonically growing fresh
    /// one. `0` and `1` are never handed out.
    fn alloc_pid(&mut self) -> Result<Pid, Errno> {
        while let Some(pid) = self.free_pids.pop() {
            if pid > PID_INIT {
                return Ok(pid);
            }
        }
        loop {
            let pid = self.next_pid.max(PID_INIT + 1);
            if self.get(pid).is_none() {
                self.next_pid = pid.saturating_add(1);
                return Ok(pid);
            }
            if pid == Pid::MAX {
                return Err(Errno::Again);
            }
            self.next_pid = pid + 1;
        }
    }

    /// Where orphans of `pid` should go: init, else the idle task.
    fn reparent_target(&self, pid: Pid) -> Option<Pid> {
        for candidate in [PID_INIT, PID_IDLE] {
            if candidate == pid {
                continue;
            }
            if let Some(proc) = self.get(candidate) {
                if !proc.is_zombie() {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

impl Default for ProcessTable {
    fn default() -> Self {
        Self::new()
    }
}
