//! Syscall dispatcher: syscall number -> handler.
//!
//! The table is a static slice (no allocation, no lazy initialisation). Lookup
//! is a linear scan; with ~40 entries that is cheaper than a hash and keeps
//! the code `no_std`- and const-friendly. Unknown numbers return
//! [`Errno::NoSys`].

use rkos_linux_abi::{Errno, SyscallArgs, SyscallResult, NR};

/// Everything a syscall handler may touch.
///
/// The user-mode runner builds this once per syscall from its own state. The
/// `brk` and `mmap_hint` fields are `&mut u64` so the runner can observe the
/// heap break and the mmap bump pointer after the call and update its page
/// tables accordingly.
pub struct SyscallCtx<'a> {
    /// Validated access to the current process' memory.
    pub mem: &'a mut dyn rkos_linux_abi::UserMemory,
    /// Open file descriptions (regular files, `/dev/*`, ...).
    pub files: &'a mut dyn rkos_linux_abi::FileTable,
    /// The controlling console/TTY (`fd` 0/1/2).
    pub console: &'a mut dyn rkos_linux_abi::Console,
    /// Process operations (ids, exit, yield, sleep).
    pub proc: &'a mut dyn rkos_linux_abi::ProcessApi,
    /// Current program break (heap end), starts at [`crate::mem::HEAP_BASE`].
    pub brk: &'a mut u64,
    /// Next free user address for `mmap` (bump allocator).
    pub mmap_hint: &'a mut u64,
    /// Milliseconds since boot (monotonic). Used for `clock_gettime`,
    /// `sysinfo`, sleep deadlines and `getrandom` seeding.
    pub epoch_ms: u64,
    /// Optional wall clock (RTC). When present, `CLOCK_REALTIME`,
    /// `gettimeofday` and absolute realtime sleeps use it; otherwise they fall
    /// back to [`SyscallCtx::epoch_ms`].
    pub clock: Option<&'a dyn rkos_linux_abi::Clock>,
}

impl<'a> SyscallCtx<'a> {
    /// Build a context from the runner's state.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mem: &'a mut dyn rkos_linux_abi::UserMemory,
        files: &'a mut dyn rkos_linux_abi::FileTable,
        console: &'a mut dyn rkos_linux_abi::Console,
        proc: &'a mut dyn rkos_linux_abi::ProcessApi,
        brk: &'a mut u64,
        mmap_hint: &'a mut u64,
        epoch_ms: u64,
    ) -> Self {
        Self {
            mem,
            files,
            console,
            proc,
            brk,
            mmap_hint,
            epoch_ms,
            clock: None,
        }
    }

    /// Attach a wall clock (RTC) source.
    pub fn with_clock(mut self, clock: &'a dyn rkos_linux_abi::Clock) -> Self {
        self.clock = Some(clock);
        self
    }
}

/// Signature of a syscall handler.
pub type Handler = for<'a, 'b, 'c> fn(&'a mut SyscallCtx<'b>, &'c SyscallArgs) -> SyscallResult;

/// One entry of the syscall table.
pub struct SyscallEntry {
    /// Linux aarch64 syscall number (from [`NR`]).
    pub nr: u64,
    /// Diagnostic name (used by logs/tests, never by the hot path).
    pub name: &'static str,
    /// Implementation.
    pub handler: Handler,
}

/// The complete table, grouped by topic. `dispatch` scans it linearly and
/// `tests/dispatch.rs` checks that every number is unique and dispatched.
pub static TABLE: &[SyscallEntry] = &[
    // --- rkos extensions --------------------------------------------------
    SyscallEntry {
        nr: NR::rkos_net_ping,
        name: "net_ping",
        handler: crate::net::net_ping,
    },
    // --- memory -----------------------------------------------------------
    SyscallEntry {
        nr: NR::brk,
        name: "brk",
        handler: crate::mem::brk,
    },
    SyscallEntry {
        nr: NR::munmap,
        name: "munmap",
        handler: crate::mem::munmap,
    },
    SyscallEntry {
        nr: NR::mremap,
        name: "mremap",
        handler: crate::mem::mremap,
    },
    SyscallEntry {
        nr: NR::mmap,
        name: "mmap",
        handler: crate::mem::mmap,
    },
    SyscallEntry {
        nr: NR::mprotect,
        name: "mprotect",
        handler: crate::mem::mprotect,
    },
    SyscallEntry {
        nr: NR::msync,
        name: "msync",
        handler: crate::mem::msync,
    },
    SyscallEntry {
        nr: NR::mlock,
        name: "mlock",
        handler: crate::mem::mlock,
    },
    SyscallEntry {
        nr: NR::munlock,
        name: "munlock",
        handler: crate::mem::munlock,
    },
    SyscallEntry {
        nr: NR::mlockall,
        name: "mlockall",
        handler: crate::mem::mlockall,
    },
    SyscallEntry {
        nr: NR::munlockall,
        name: "munlockall",
        handler: crate::mem::munlockall,
    },
    SyscallEntry {
        nr: NR::madvise,
        name: "madvise",
        handler: crate::mem::madvise,
    },
    // --- basic / process --------------------------------------------------
    SyscallEntry {
        nr: NR::dup,
        name: "dup",
        handler: crate::misc::dup,
    },
    SyscallEntry {
        nr: NR::dup3,
        name: "dup3",
        handler: crate::misc::dup3,
    },
    SyscallEntry {
        nr: NR::fcntl,
        name: "fcntl",
        handler: crate::misc::fcntl,
    },
    SyscallEntry {
        nr: NR::ioctl,
        name: "ioctl",
        handler: crate::misc::ioctl,
    },
    SyscallEntry {
        nr: NR::openat,
        name: "openat",
        handler: crate::misc::openat,
    },
    SyscallEntry {
        nr: NR::mkdirat,
        name: "mkdirat",
        handler: crate::misc::mkdirat,
    },
    SyscallEntry {
        nr: NR::close,
        name: "close",
        handler: crate::misc::close,
    },
    SyscallEntry {
        nr: NR::fsync,
        name: "fsync",
        handler: crate::misc::fsync,
    },
    SyscallEntry {
        nr: NR::fdatasync,
        name: "fdatasync",
        handler: crate::misc::fsync,
    },
    SyscallEntry {
        nr: NR::getdents64,
        name: "getdents64",
        handler: crate::misc::getdents64,
    },
    SyscallEntry {
        nr: NR::fstat,
        name: "fstat",
        handler: crate::misc::fstat,
    },
    SyscallEntry {
        nr: NR::pipe2,
        name: "pipe2",
        handler: crate::misc::pipe2,
    },
    SyscallEntry {
        nr: NR::lseek,
        name: "lseek",
        handler: crate::misc::lseek,
    },
    SyscallEntry {
        nr: NR::read,
        name: "read",
        handler: crate::misc::read,
    },
    SyscallEntry {
        nr: NR::write,
        name: "write",
        handler: crate::misc::write,
    },
    SyscallEntry {
        nr: NR::readv,
        name: "readv",
        handler: crate::misc::readv,
    },
    SyscallEntry {
        nr: NR::writev,
        name: "writev",
        handler: crate::misc::writev,
    },
    SyscallEntry {
        nr: NR::exit,
        name: "exit",
        handler: crate::misc::exit,
    },
    SyscallEntry {
        nr: NR::exit_group,
        name: "exit_group",
        handler: crate::misc::exit_group,
    },
    SyscallEntry {
        nr: NR::set_tid_address,
        name: "set_tid_address",
        handler: crate::misc::set_tid_address,
    },
    SyscallEntry {
        nr: NR::futex,
        name: "futex",
        handler: crate::misc::futex,
    },
    SyscallEntry {
        nr: NR::set_robust_list,
        name: "set_robust_list",
        handler: crate::misc::set_robust_list,
    },
    SyscallEntry {
        nr: NR::nanosleep,
        name: "nanosleep",
        handler: crate::misc::nanosleep,
    },
    SyscallEntry {
        nr: NR::clock_gettime,
        name: "clock_gettime",
        handler: crate::misc::clock_gettime,
    },
    SyscallEntry {
        nr: NR::clock_getres,
        name: "clock_getres",
        handler: crate::misc::clock_getres,
    },
    SyscallEntry {
        nr: NR::clock_nanosleep,
        name: "clock_nanosleep",
        handler: crate::misc::clock_nanosleep,
    },
    SyscallEntry {
        nr: NR::sched_yield,
        name: "sched_yield",
        handler: crate::misc::sched_yield,
    },
    SyscallEntry {
        nr: NR::rt_sigaction,
        name: "rt_sigaction",
        handler: crate::misc::rt_sigaction,
    },
    SyscallEntry {
        nr: NR::rt_sigprocmask,
        name: "rt_sigprocmask",
        handler: crate::misc::rt_sigprocmask,
    },
    SyscallEntry {
        nr: NR::rt_sigreturn,
        name: "rt_sigreturn",
        handler: crate::misc::rt_sigreturn,
    },
    SyscallEntry {
        nr: NR::uname,
        name: "uname",
        handler: crate::misc::uname,
    },
    SyscallEntry {
        nr: NR::gettimeofday,
        name: "gettimeofday",
        handler: crate::misc::gettimeofday,
    },
    SyscallEntry {
        nr: NR::getpid,
        name: "getpid",
        handler: crate::misc::getpid,
    },
    SyscallEntry {
        nr: NR::getppid,
        name: "getppid",
        handler: crate::misc::getppid,
    },
    SyscallEntry {
        nr: NR::getuid,
        name: "getuid",
        handler: crate::misc::getuid,
    },
    SyscallEntry {
        nr: NR::geteuid,
        name: "geteuid",
        handler: crate::misc::geteuid,
    },
    SyscallEntry {
        nr: NR::getgid,
        name: "getgid",
        handler: crate::misc::getgid,
    },
    SyscallEntry {
        nr: NR::getegid,
        name: "getegid",
        handler: crate::misc::getegid,
    },
    SyscallEntry {
        nr: NR::gettid,
        name: "gettid",
        handler: crate::misc::gettid,
    },
    SyscallEntry {
        nr: NR::sysinfo,
        name: "sysinfo",
        handler: crate::misc::sysinfo,
    },
    SyscallEntry {
        nr: NR::prlimit64,
        name: "prlimit64",
        handler: crate::misc::prlimit64,
    },
    SyscallEntry {
        nr: NR::getrandom,
        name: "getrandom",
        handler: crate::misc::getrandom,
    },
    // --- event loop -------------------------------------------------------
    SyscallEntry {
        nr: NR::pselect6,
        name: "pselect6",
        handler: crate::event::pselect6,
    },
    SyscallEntry {
        nr: NR::ppoll,
        name: "ppoll",
        handler: crate::event::ppoll,
    },
    // --- processes --------------------------------------------------------
    SyscallEntry {
        nr: NR::clone,
        name: "clone",
        handler: crate::process::clone,
    },
    SyscallEntry {
        nr: NR::execve,
        name: "execve",
        handler: crate::process::execve,
    },
    SyscallEntry {
        nr: NR::wait4,
        name: "wait4",
        handler: crate::process::wait4,
    },
    // --- shared memory / files of the surface protocol --------------------
    SyscallEntry {
        nr: NR::ftruncate,
        name: "ftruncate",
        handler: crate::misc::ftruncate,
    },
    SyscallEntry {
        nr: NR::memfd_create,
        name: "memfd_create",
        handler: crate::misc::memfd_create,
    },
    // --- AF_UNIX sockets (Mini-Surface) -----------------------------------
    SyscallEntry {
        nr: NR::socket,
        name: "socket",
        handler: crate::socket::socket,
    },
    SyscallEntry {
        nr: NR::socketpair,
        name: "socketpair",
        handler: crate::socket::socketpair,
    },
    SyscallEntry {
        nr: NR::bind,
        name: "bind",
        handler: crate::socket::bind,
    },
    SyscallEntry {
        nr: NR::listen,
        name: "listen",
        handler: crate::socket::listen,
    },
    SyscallEntry {
        nr: NR::accept,
        name: "accept",
        handler: crate::socket::accept,
    },
    SyscallEntry {
        nr: NR::connect,
        name: "connect",
        handler: crate::socket::connect,
    },
    SyscallEntry {
        nr: NR::sendmsg,
        name: "sendmsg",
        handler: crate::socket::sendmsg,
    },
    SyscallEntry {
        nr: NR::sendto,
        name: "sendto",
        handler: crate::socket::sendto,
    },
    SyscallEntry {
        nr: NR::recvfrom,
        name: "recvfrom",
        handler: crate::socket::recvfrom,
    },
    SyscallEntry {
        nr: NR::setsockopt,
        name: "setsockopt",
        handler: crate::socket::setsockopt,
    },
    SyscallEntry {
        nr: NR::getsockopt,
        name: "getsockopt",
        handler: crate::socket::getsockopt,
    },
    SyscallEntry {
        nr: NR::shutdown,
        name: "shutdown",
        handler: crate::socket::shutdown,
    },
    SyscallEntry {
        nr: NR::recvmsg,
        name: "recvmsg",
        handler: crate::socket::recvmsg,
    },
    SyscallEntry {
        nr: NR::accept4,
        name: "accept4",
        handler: crate::socket::accept4,
    },
];

/// Look up a syscall name without dispatching it.
pub fn name_of(nr: u64) -> Option<&'static str> {
    TABLE.iter().find(|e| e.nr == nr).map(|e| e.name)
}

/// Execute syscall `nr` with `args`.
///
/// Unknown numbers yield [`Errno::NoSys`]. The function never panics, never
/// allocates and never sleeps outside of the explicit sleep syscalls.
pub fn dispatch(ctx: &mut SyscallCtx<'_>, nr: u64, args: &SyscallArgs) -> SyscallResult {
    for entry in TABLE {
        if entry.nr == nr {
            return (entry.handler)(ctx, args);
        }
    }
    Err(Errno::NoSys)
}
