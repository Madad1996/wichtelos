//! POSIX signals: signal sets, pending delivery, dispositions and default
//! actions.
//!
//! Signals are modelled as bits: bit `n - 1` of a [`SigSet`] represents signal
//! number `n`. Only a subset of the Linux signals has a typed [`Signal`]
//! constant, but every number from 1 to 64 is representable so that
//! `rt_sigprocmask` can pass a full Linux `sigset_t` through unchanged.
//!
//! This module is *pure state*. It never touches the process table, user memory
//! or the scheduler; the caller ([`crate::System`] or the syscall glue) decides
//! what a delivered signal actually does to a process. That keeps the policy
//! testable on the host and keeps the signal ABI independent of the runner.

use rkos_linux_abi::abi::Errno;

/// A signal set: bit `n - 1` stands for signal number `n` (Linux `sigset_t`
/// subset, 64 signals).
pub type SigSet = u64;

/// Number of signal numbers representable in a [`SigSet`].
pub const NSIG: usize = 64;

/// Lowest valid signal number.
pub const MIN_SIG: u64 = 1;

/// Highest signal number representable in a [`SigSet`].
pub const MAX_SIG: u64 = 64;

/// Signal numbers with a dedicated constant in this crate.
///
/// The numbers are the Linux AArch64 values (`include/uapi/asm-generic/signal.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Signal {
    /// `SIGINT` (2): interactive attention (Ctrl-C).
    SigInt = 2,
    /// `SIGQUIT` (3): interactive quit, dumps core by default.
    SigQuit = 3,
    /// `SIGILL` (4): illegal instruction.
    SigIll = 4,
    /// `SIGBUS` (7): bus error.
    SigBus = 7,
    /// `SIGKILL` (9): forced termination, cannot be caught or blocked.
    SigKill = 9,
    /// `SIGSEGV` (11): invalid memory reference.
    SigSegv = 11,
    /// `SIGPIPE` (13): write to a broken pipe.
    SigPipe = 13,
    /// `SIGTERM` (15): polite termination request.
    SigTerm = 15,
    /// `SIGCHLD` (17): a child changed state (default: ignore).
    SigChld = 17,
    /// `SIGCONT` (18): continue a stopped process.
    SigCont = 18,
    /// `SIGSTOP` (19): stop a process, cannot be caught or blocked.
    SigStop = 19,
}

impl Signal {
    /// Every signal named by this crate, in ascending number order.
    pub const ALL: [Signal; 11] = [
        Signal::SigInt,
        Signal::SigQuit,
        Signal::SigIll,
        Signal::SigBus,
        Signal::SigKill,
        Signal::SigSegv,
        Signal::SigPipe,
        Signal::SigTerm,
        Signal::SigChld,
        Signal::SigCont,
        Signal::SigStop,
    ];

    /// The Linux signal number (`1..=64`).
    pub const fn number(self) -> u64 {
        self as u64
    }

    /// The bit this signal occupies in a [`SigSet`].
    pub const fn bit(self) -> SigSet {
        bit_of(self.number())
    }

    /// Look up a typed signal by its Linux number.
    pub const fn from_number(number: u64) -> Option<Self> {
        match number {
            2 => Some(Signal::SigInt),
            3 => Some(Signal::SigQuit),
            4 => Some(Signal::SigIll),
            7 => Some(Signal::SigBus),
            9 => Some(Signal::SigKill),
            11 => Some(Signal::SigSegv),
            13 => Some(Signal::SigPipe),
            15 => Some(Signal::SigTerm),
            17 => Some(Signal::SigChld),
            18 => Some(Signal::SigCont),
            19 => Some(Signal::SigStop),
            _ => None,
        }
    }

    /// `false` for `SIGKILL` and `SIGSTOP`: those cannot be caught, ignored or
    /// blocked.
    pub const fn is_catchable(self) -> bool {
        !matches!(self, Signal::SigKill | Signal::SigStop)
    }

    /// The Linux default action for this signal.
    ///
    /// `SIGCHLD` is ignored, `SIGSTOP`/`SIGCONT` stop/continue, the
    /// memory-fault signals dump core, everything else terminates. `SIGKILL` is
    /// the uncatchable terminate case.
    pub const fn default_action(self) -> DefaultAction {
        match self {
            Signal::SigChld => DefaultAction::Ignore,
            Signal::SigStop => DefaultAction::Stop,
            Signal::SigCont => DefaultAction::Continue,
            Signal::SigQuit | Signal::SigIll | Signal::SigBus | Signal::SigSegv => {
                DefaultAction::Core
            }
            Signal::SigInt | Signal::SigKill | Signal::SigPipe | Signal::SigTerm => {
                DefaultAction::Terminate
            }
        }
    }
}

/// What happens when a signal has no user handler (`SIG_DFL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultAction {
    /// Terminate the process.
    Terminate,
    /// Terminate the process and record a core dump.
    Core,
    /// Drop the signal.
    Ignore,
    /// Stop the process (until `SIGCONT`).
    Stop,
    /// Continue a stopped process.
    Continue,
}

impl DefaultAction {
    /// `true` when the default action ends the process.
    pub const fn is_fatal(self) -> bool {
        matches!(self, DefaultAction::Terminate | DefaultAction::Core)
    }

    /// `true` when the default action also dumps core.
    pub const fn dumps_core(self) -> bool {
        matches!(self, DefaultAction::Core)
    }
}

/// `SIG_DFL`: apply the default action.
pub const SIG_DFL: u64 = 0;
/// `SIG_IGN`: ignore the signal.
pub const SIG_IGN: u64 = 1;

/// `SA_NOCLDSTOP`: do not send `SIGCHLD` when a child stops.
pub const SA_NOCLDSTOP: u32 = 0x0000_0001;
/// `SA_NOCLDWAIT`: do not create zombies for children.
pub const SA_NOCLDWAIT: u32 = 0x0000_0002;
/// `SA_SIGINFO`: the handler takes a `siginfo_t`.
pub const SA_SIGINFO: u32 = 0x0000_0004;
/// `SA_ONSTACK`: run the handler on the alternate signal stack.
pub const SA_ONSTACK: u32 = 0x0800_0000;
/// `SA_RESTART`: restart interrupted syscalls.
pub const SA_RESTART: u32 = 0x1000_0000;
/// `SA_NODEFER`: do not block the signal inside its own handler.
pub const SA_NODEFER: u32 = 0x4000_0000;
/// `SA_RESETHAND`: reset the disposition to `SIG_DFL` on entry.
pub const SA_RESETHAND: u32 = 0x8000_0000;
/// `SA_RESTORER`: `restorer` holds the return trampoline (rt_sigreturn).
pub const SA_RESTORER: u32 = 0x0400_0000;

/// `SIG_BLOCK` for `rt_sigprocmask`.
pub const SIG_BLOCK: u32 = 0;
/// `SIG_UNBLOCK` for `rt_sigprocmask`.
pub const SIG_UNBLOCK: u32 = 1;
/// `SIG_SETMASK` for `rt_sigprocmask`.
pub const SIG_SETMASK: u32 = 2;

/// A signal disposition as installed by `rt_sigaction`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignalAction {
    /// `SIG_DFL` (0), `SIG_IGN` (1) or the user-space handler address.
    pub handler: u64,
    /// `SA_*` flags.
    pub flags: u32,
    /// Signals blocked while the handler runs.
    pub mask: SigSet,
    /// Trampoline for `rt_sigreturn` (`SA_RESTORER`).
    pub restorer: u64,
}

impl SignalAction {
    /// The default disposition (`SIG_DFL`).
    pub const DFL: Self = Self {
        handler: SIG_DFL,
        flags: 0,
        mask: 0,
        restorer: 0,
    };

    /// The ignore disposition (`SIG_IGN`).
    pub const IGN: Self = Self {
        handler: SIG_IGN,
        flags: 0,
        mask: 0,
        restorer: 0,
    };

    /// `true` for `SIG_DFL`.
    pub const fn is_default(self) -> bool {
        self.handler == SIG_DFL
    }

    /// `true` for `SIG_IGN`.
    pub const fn is_ignore(self) -> bool {
        self.handler == SIG_IGN
    }

    /// `true` when a user-space handler is installed.
    pub const fn is_custom(self) -> bool {
        self.handler != SIG_DFL && self.handler != SIG_IGN
    }
}

/// Number of disposition slots: index by signal number, slot 0 is unused.
const SIGNAL_SLOTS: usize = NSIG + 1;

/// The signal state Linux keeps per task: blocked mask and dispositions.
///
/// Pending signals live in [`crate::table::Process::pending_signals`] because
/// they are part of the task state the table already exposes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalState {
    blocked: SigSet,
    actions: [SignalAction; SIGNAL_SLOTS],
}

impl SignalState {
    /// A fresh state: nothing blocked, every signal at `SIG_DFL`.
    pub const fn new() -> Self {
        Self {
            blocked: 0,
            actions: [SignalAction::DFL; SIGNAL_SLOTS],
        }
    }

    /// The current disposition of `signal`.
    pub fn action(&self, signal: Signal) -> SignalAction {
        self.actions
            .get(signal.number() as usize)
            .copied()
            .unwrap_or(SignalAction::DFL)
    }

    /// Install a disposition (`rt_sigaction`).
    ///
    /// `SIGKILL` and `SIGSTOP` reject anything but `SIG_DFL` with `EINVAL`;
    /// bits for them are silently dropped from the handler mask, exactly like
    /// Linux does.
    pub fn set_action(&mut self, signal: Signal, action: SignalAction) -> Result<(), Errno> {
        if !signal.is_catchable() && !action.is_default() {
            return Err(Errno::Inval);
        }
        let mut action = action;
        action.mask = unblockable(action.mask);
        match self.actions.get_mut(signal.number() as usize) {
            Some(slot) => {
                *slot = action;
                Ok(())
            }
            None => Err(Errno::Inval),
        }
    }

    /// `true` when the signal's disposition is `SIG_IGN`.
    pub fn is_ignored(&self, signal: Signal) -> bool {
        self.action(signal).is_ignore()
    }

    /// `true` when the signal's disposition is `SIG_DFL`.
    pub fn is_default(&self, signal: Signal) -> bool {
        self.action(signal).is_default()
    }

    /// The blocked signal mask.
    pub fn blocked(&self) -> SigSet {
        self.blocked
    }

    /// Replace the blocked mask; `SIGKILL`/`SIGSTOP` are always clear.
    /// Returns the previous mask (`rt_sigprocmask` with `SIG_SETMASK`).
    pub fn set_blocked(&mut self, mask: SigSet) -> SigSet {
        let old = self.blocked;
        self.blocked = unblockable(mask);
        old
    }

    /// Block `signal`. Returns `false` for `SIGKILL`/`SIGSTOP`.
    pub fn block(&mut self, signal: Signal) -> bool {
        if !signal.is_catchable() {
            return false;
        }
        let bit = signal.bit();
        let changed = self.blocked & bit == 0;
        self.blocked |= bit;
        changed
    }

    /// Unblock `signal`. Returns `true` when it was blocked before.
    pub fn unblock(&mut self, signal: Signal) -> bool {
        let bit = signal.bit();
        let changed = self.blocked & bit != 0;
        self.blocked &= !bit;
        changed
    }

    /// `true` when `signal` is currently blocked.
    pub fn is_blocked(&self, signal: Signal) -> bool {
        self.blocked & signal.bit() != 0
    }

    /// `rt_sigprocmask`: apply `set` according to `how`, return the old mask.
    pub fn sigprocmask(&mut self, how: u32, set: SigSet) -> Result<SigSet, Errno> {
        let old = self.blocked;
        let next = match how {
            SIG_BLOCK => old | set,
            SIG_UNBLOCK => old & !set,
            SIG_SETMASK => set,
            _ => return Err(Errno::Inval),
        };
        self.blocked = unblockable(next);
        Ok(old)
    }

    /// `execve` resets every caught signal to `SIG_DFL`; explicitly ignored
    /// signals stay ignored and the blocked mask is preserved (Linux rules).
    pub fn reset_for_exec(&mut self) {
        for slot in self.actions.iter_mut() {
            if !slot.is_ignore() {
                *slot = SignalAction::DFL;
            }
        }
    }

    /// Classify how `signal` would be handled with the current disposition.
    pub fn classify(&self, signal: Signal) -> Delivery {
        let action = self.action(signal);
        if action.is_ignore() {
            Delivery::Ignore
        } else if action.is_custom() {
            Delivery::Handler(action.handler)
        } else {
            Delivery::Default(signal.default_action())
        }
    }
}

impl Default for SignalState {
    fn default() -> Self {
        Self::new()
    }
}

/// How a signal is handled once it is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Run the user handler at this address.
    Handler(u64),
    /// Drop the signal (`SIG_IGN`).
    Ignore,
    /// Apply the Linux default action.
    Default(DefaultAction),
}

/// The bit for a raw Linux signal number; `0` for numbers outside `1..=64`.
// `bit_of` is a `const fn`, so the const-friendly comparison stays instead of
// `RangeInclusive::contains` (which is not const on the supported toolchains).
#[allow(clippy::manual_range_contains)]
pub const fn bit_of(number: u64) -> SigSet {
    if number < MIN_SIG || number > MAX_SIG {
        0
    } else {
        1u64 << (number - 1)
    }
}

/// Remove the bits of `SIGKILL` and `SIGSTOP` from a set: neither can ever be
/// blocked.
pub const fn unblockable(set: SigSet) -> SigSet {
    set & !(Signal::SigKill.bit() | Signal::SigStop.bit())
}

/// Make `signal` pending. Returns `true` when it was not pending before.
pub fn raise(set: &mut SigSet, signal: Signal) -> bool {
    let bit = signal.bit();
    let raised = *set & bit == 0;
    *set |= bit;
    raised
}

/// Make a raw signal number pending (`kill(2)` accepts any number).
///
/// `EINVAL` for `0` and for numbers above [`MAX_SIG`]; signal 0 is the
/// "existence check" pseudo signal and is handled by the syscall layer.
pub fn raise_number(set: &mut SigSet, number: u64) -> Result<bool, Errno> {
    if !(MIN_SIG..=MAX_SIG).contains(&number) {
        return Err(Errno::Inval);
    }
    let bit = bit_of(number);
    let raised = *set & bit == 0;
    *set |= bit;
    Ok(raised)
}

/// The lowest-numbered pending signal, as a Linux signal number.
///
/// Linux delivers lower signal numbers first, so this is also the next signal
/// that would be delivered.
pub fn pending(set: SigSet) -> Option<u64> {
    if set == 0 {
        None
    } else {
        Some(set.trailing_zeros() as u64 + 1)
    }
}

/// Take the lowest-numbered pending signal out of the set.
pub fn take_pending(set: &mut SigSet) -> Option<u64> {
    let number = pending(*set)?;
    *set &= !bit_of(number);
    Some(number)
}

/// `true` when `signal` is pending.
pub fn is_pending(set: SigSet, signal: Signal) -> bool {
    set & signal.bit() != 0
}

/// Drop `signal` from the pending set.
pub fn clear_pending(set: &mut SigSet, signal: Signal) {
    *set &= !signal.bit();
}

/// The lowest-numbered pending signal that is not blocked, i.e. the one the
/// next trip back to user mode has to deliver.
pub fn deliverable(pending: SigSet, blocked: SigSet) -> Option<u64> {
    let ready = pending & !blocked;
    if ready == 0 {
        None
    } else {
        Some(ready.trailing_zeros() as u64 + 1)
    }
}
