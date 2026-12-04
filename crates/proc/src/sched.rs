//! A deliberately simple cooperative scheduler: one CPU, no preemption, no
//! context-switch code.
//!
//! The scheduler owns the run queue and decides *who* runs next; it never
//! touches registers or stacks. The switch itself belongs to the EL0 runner,
//! which implements [`ContextSwitch`]. That split keeps this crate host-testable
//! and free of architecture code:
//!
//! ```text
//! syscall/IRQ ──► Scheduler::schedule(&mut runner) ──► Scheduler::next()
//!                                                        │
//!                                    runner.switch_to(next)  (saves/restores)
//! ```
//!
//! Semantics of the run queue:
//!
//! * The run queue holds *runnable* PIDs (`Ready`), never the currently running
//!   one and never a blocked one. That invariant is what makes round-robin
//!   deterministic: [`Scheduler::schedule`] requeues the current PID at the tail,
//!   then pops the head.
//! * [`Scheduler::yield_now`] gives up the CPU voluntarily: the current PID goes
//!   to the tail, `current()` becomes `None`, and the next [`Scheduler::schedule`]
//!   picks the new head.
//! * [`Scheduler::block`] takes a PID out of the rotation entirely until
//!   [`Scheduler::unblock`] puts it back at the tail.
//! * [`Scheduler::next`] is the low-level primitive behind `schedule`: it pops
//!   the head and makes it current *without* requeueing the previous PID. Use it
//!   only when the caller has already retired the current process (for example
//!   a zombie that must not run again).

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::table::{Pid, ProcessTable, State};

/// Implemented by the EL0 runner: performs the real register/stack switch.
///
/// The process layer calls [`ContextSwitch::switch_to`] exactly once per
/// dispatch (and never with the PID that is already running). The runner is
/// responsible for saving the old context, restoring the new one, switching
/// `TTBR0`/`TPIDR_EL0` for the new process (if needed) and returning to EL0.
pub trait ContextSwitch {
    /// Switch the CPU to `next`, which the scheduler has already made current.
    fn switch_to(&mut self, next: Pid);
}

/// Cooperative round-robin scheduler over a single CPU.
#[derive(Clone, Debug, Default)]
pub struct Scheduler {
    run_queue: VecDeque<Pid>,
    current: Option<Pid>,
    blocked: Vec<Pid>,
    switches: u64,
}

impl Scheduler {
    /// An empty scheduler: no current process, empty run queue.
    pub fn new() -> Self {
        Self {
            run_queue: VecDeque::new(),
            current: None,
            blocked: Vec::new(),
            switches: 0,
        }
    }

    /// Put a process on the run queue (tail).
    ///
    /// Returns `false` when it is already current, already queued or blocked.
    pub fn spawn(&mut self, pid: Pid) -> bool {
        if self.current == Some(pid) || self.blocked.contains(&pid) || self.run_queue.contains(&pid)
        {
            return false;
        }
        self.run_queue.push_back(pid);
        true
    }

    /// Give up the CPU voluntarily.
    ///
    /// The current PID moves to the tail of the run queue and stops being
    /// current, so the next [`Scheduler::schedule`] dispatches the new head.
    /// Returns the PID that yielded, or `None` when nothing was running.
    pub fn yield_now(&mut self) -> Option<Pid> {
        let pid = self.current?;
        let blocked = self.blocked.contains(&pid);
        if !blocked && !self.run_queue.contains(&pid) {
            self.run_queue.push_back(pid);
        }
        self.current = None;
        Some(pid)
    }

    /// Remove a process from the rotation until [`Scheduler::unblock`].
    ///
    /// Returns `true` when the PID was current or queued before (i.e. the call
    /// actually blocked a runnable process).
    pub fn block(&mut self, pid: Pid) -> bool {
        let was_current = self.current == Some(pid);
        if was_current {
            self.current = None;
        }
        let was_queued = self.remove_queued(pid);
        if !self.blocked.contains(&pid) {
            self.blocked.push(pid);
        }
        was_current || was_queued
    }

    /// Make a blocked process runnable again (tail of the run queue).
    ///
    /// Returns `true` when the PID was actually blocked before.
    pub fn unblock(&mut self, pid: Pid) -> bool {
        let Some(index) = self.blocked.iter().position(|entry| *entry == pid) else {
            return false;
        };
        self.blocked.remove(index);
        if self.current != Some(pid) && !self.run_queue.contains(&pid) {
            self.run_queue.push_back(pid);
        }
        true
    }

    /// The currently running PID.
    pub fn current(&self) -> Option<Pid> {
        self.current
    }

    /// Pick the next runnable PID and make it current.
    ///
    /// This does **not** requeue the previous current process and does not
    /// switch contexts; use [`Scheduler::schedule`] for normal round-robin. It
    /// exists for paths that already retired the running process and for tests.
    ///
    /// The name is part of the process-layer contract; it is not an `Iterator`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<Pid> {
        while let Some(pid) = self.run_queue.pop_front() {
            // Defensive: a blocked PID must never be dispatched, even if a
            // caller managed to get it into the queue.
            if self.blocked.contains(&pid) {
                continue;
            }
            self.current = Some(pid);
            return Some(pid);
        }
        self.current = None;
        None
    }

    /// Round-robin dispatch: requeue the current process (if still runnable),
    /// pick the next one and let the runner switch to it.
    ///
    /// Returns the PID that now runs, or `None` when nothing is runnable (the
    /// caller then falls back to the idle task or halts). `switch_to` is not
    /// called when the same PID keeps running.
    pub fn schedule(&mut self, ctx: &mut dyn ContextSwitch) -> Option<Pid> {
        let previous = self.current;
        if let Some(pid) = previous {
            if self.blocked.contains(&pid) {
                self.current = None;
            } else if !self.run_queue.contains(&pid) {
                self.run_queue.push_back(pid);
            }
        }
        let next = self.next();
        match next {
            Some(pid) => {
                if Some(pid) != previous {
                    self.switches += 1;
                    ctx.switch_to(pid);
                }
                Some(pid)
            }
            None => None,
        }
    }

    /// Forget a PID completely (exit, reap, force kill).
    ///
    /// Returns `true` when the scheduler knew the PID in any state.
    pub fn remove(&mut self, pid: Pid) -> bool {
        let mut known = false;
        if self.current == Some(pid) {
            self.current = None;
            known = true;
        }
        if self.remove_queued(pid) {
            known = true;
        }
        if let Some(index) = self.blocked.iter().position(|entry| *entry == pid) {
            self.blocked.remove(index);
            known = true;
        }
        known
    }

    /// `true` when the PID is current or on the run queue.
    pub fn is_runnable(&self, pid: Pid) -> bool {
        self.current == Some(pid) || self.run_queue.contains(&pid)
    }

    /// `true` when the PID is blocked.
    pub fn is_blocked(&self, pid: Pid) -> bool {
        self.blocked.contains(&pid)
    }

    /// Run queue snapshot in dispatch order (the current PID is not included).
    pub fn runnable(&self) -> Vec<Pid> {
        self.run_queue.iter().copied().collect()
    }

    /// Number of runnable PIDs waiting (excluding the current one).
    pub fn run_queue_len(&self) -> usize {
        self.run_queue.len()
    }

    /// Number of context switches performed by [`Scheduler::schedule`].
    pub fn switches(&self) -> u64 {
        self.switches
    }

    /// Mirror the scheduler's view (current / queued / blocked) into the process
    /// table's [`State`] field.
    ///
    /// Zombies and stopped processes keep their state: they are owned by the
    /// exit/signal paths, not by the scheduler.
    pub fn set_state(&self, table: &mut ProcessTable) {
        let pids: Vec<Pid> = table.iter().map(|proc| proc.pid).collect();
        for pid in pids {
            let state = if self.current == Some(pid) {
                State::Running
            } else if self.blocked.contains(&pid) {
                State::Blocked
            } else if self.run_queue.contains(&pid) {
                State::Ready
            } else {
                continue;
            };
            if let Some(proc) = table.get_mut(pid) {
                if proc.state == State::Zombie || proc.state == State::Stopped {
                    continue;
                }
                proc.state = state;
            }
        }
    }

    fn remove_queued(&mut self, pid: Pid) -> bool {
        match self.run_queue.iter().position(|entry| *entry == pid) {
            Some(index) => {
                self.run_queue.remove(index);
                true
            }
            None => false,
        }
    }
}
