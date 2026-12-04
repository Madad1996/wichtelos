//! `execve`: replace a process image.
//!
//! The ELF parsing, the address-space surgery and the user-stack setup belong to
//! the EL0 runner, which implements [`ExecBackend`]. This module owns the
//! *process* side of `execve`:
//!
//! 1. argument limits (`E2BIG`),
//! 2. loading through the backend (a failure leaves the process completely
//!    untouched, as Linux requires),
//! 3. `CLOEXEC` file descriptors (closed *after* a successful load),
//! 4. signal rules: caught signals fall back to `SIG_DFL`, ignored signals stay
//!    ignored, the blocked mask survives, pending signals are dropped,
//! 5. `tls`, `robust_list`, `clear_child_tid` and the user stack are reset,
//! 6. a `CLONE_VFORK` parent is reported so the caller can wake it.

use rkos_linux_abi::abi::Errno;

use crate::table::{Pid, ProcessTable, State};

/// Maximum length of a single `argv`/`envp` string (Linux `MAX_ARG_STRLEN`).
pub const MAX_ARG_STRLEN: usize = 128 * 1024;

/// Maximum total size of `argv` plus `envp` (Linux `ARG_MAX`).
pub const MAX_ARG_BYTES: usize = 2 * 1024 * 1024;

/// Where the loaded image starts, as reported by [`ExecBackend`].
///
/// All addresses are user virtual addresses; `0` means "not provided".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadedImage {
    /// EL0 entry point (`ELF e_entry` after relocation).
    pub entry: u64,
    /// Initial user stack pointer.
    pub sp: u64,
    /// Address of the `argv` array on the new stack (`0` = backend built none).
    pub argp: u64,
    /// Address of the `envp` array on the new stack.
    pub envp: u64,
    /// Address of the auxiliary vector.
    pub auxv: u64,
    /// Address of the program headers, for `AT_PHDR`.
    pub phdr: u64,
    /// Size of one program header.
    pub phent: u16,
    /// Number of program headers.
    pub phnum: u16,
    /// Load bias added to the ELF's virtual addresses.
    pub base: u64,
    /// Address of the initial TLS image (`AT_PHDR`-style, `0` = none).
    pub tls: u64,
}

/// Implemented by the EL0 runner: load an executable into a process' address
/// space.
///
/// The backend is created **per call**: [`ExecBackend::load`] carries no process
/// id, so the runner wraps the target process' `UserSpace` (the object behind
/// that process' `address_space_id`) and maps the new image into it. `execve`
/// therefore reuses the process' address-space identity — only its mappings
/// change — which is what lets a desktop process keep its `/dev/fb0` mapping
/// while it replaces its image.
pub trait ExecBackend {
    /// Load `path` with the given arguments and environment.
    ///
    /// Returning `Err` means the image was not loaded; the process must be left
    /// unchanged. Errors map directly to the `execve` result (`ENOENT`,
    /// `EACCES`, `ENOEXEC`, ...).
    fn load(&mut self, path: &str, argv: &[&str], envp: &[&str]) -> Result<LoadedImage, Errno>;
}

/// The part of the file-descriptor table `execve` has to touch.
///
/// Implemented by the VFS/runner; mocked in host tests.
pub trait ExecFdTable {
    /// Close every descriptor opened with `O_CLOEXEC` and return how many were
    /// closed. Close errors are not reported (Linux ignores them during
    /// `execve`).
    fn close_on_exec(&mut self) -> usize;
}

/// What `execve` changed, handed back to the runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecReport {
    /// The process that now runs the new image.
    pub pid: Pid,
    /// Entry point, stack and auxiliary information for the context switch.
    pub image: LoadedImage,
    /// Number of descriptors closed because of `O_CLOEXEC`.
    pub closed_fds: usize,
    /// `CLONE_VFORK` parent to wake up, if any.
    pub wake_vfork: Option<Pid>,
}

/// `execve`: replace `pid`'s image with the program at `path`.
///
/// The arguments keep the logical order of the syscall (`pid`, `path`, `argv`,
/// `envp`); `backend` performs the load and `fds` (optional) applies the
/// `O_CLOEXEC` rule.
///
/// Error behaviour:
/// * `ENOENT` for an empty path,
/// * `E2BIG` when a string or the total argument block is too large,
/// * `ESRCH` when the process does not exist or is already a zombie,
/// * `ENOEXEC` when the backend reports an image without an entry point,
/// * `EINVAL` when the backend reports a misaligned stack pointer.
///
/// Every error before the state update leaves the process exactly as it was:
/// loading happens first, file descriptors are closed second, and the signal /
/// TLS / stack changes happen last.
///
/// On success the process ends up in [`State::Ready`]. `TPIDR_EL0` is zeroed
/// (Linux rule: the loader sets it again from the new image), so
/// [`LoadedImage::tls`] is only informational for the runner; a caller that
/// keeps the process running immediately should mark it [`State::Running`]
/// (what [`crate::System::exec`] does).
pub fn exec_image(
    table: &mut ProcessTable,
    pid: Pid,
    path: &str,
    argv: &[&str],
    envp: &[&str],
    backend: &mut dyn ExecBackend,
    fds: Option<&mut dyn ExecFdTable>,
) -> Result<ExecReport, Errno> {
    if path.is_empty() {
        return Err(Errno::NoEnt);
    }
    check_argument_size(argv, envp)?;

    {
        let proc = table.get(pid).ok_or(Errno::Srch)?;
        if proc.is_zombie() {
            return Err(Errno::Srch);
        }
    }

    // The load happens before any state change: a failed execve must not disturb
    // the old image, its descriptors or its handlers.
    let image = backend.load(path, argv, envp)?;
    if image.entry == 0 {
        return Err(Errno::NoExec);
    }
    if image.sp != 0 && image.sp & 0xf != 0 {
        return Err(Errno::Inval);
    }

    let closed_fds = match fds {
        Some(table) => table.close_on_exec(),
        None => 0,
    };

    let mut wake_vfork = None;
    if let Some(proc) = table.get_mut(pid) {
        proc.signals.reset_for_exec();
        proc.pending_signals = 0;
        proc.robust_list = 0;
        proc.tls = 0;
        proc.stack = image.sp;
        proc.clear_child_tid = 0;
        proc.exit_code = 0;
        proc.term_signal = None;
        proc.core_dumped = false;
        proc.state = State::Ready;
        wake_vfork = proc.vfork_parent.take();
    }

    Ok(ExecReport {
        pid,
        image,
        closed_fds,
        wake_vfork,
    })
}

/// `true` when a `CLONE_VFORK` parent waits for this process (helper for the
/// runner's `execve` path).
pub fn has_vfork_parent(table: &ProcessTable, pid: Pid) -> bool {
    table
        .get(pid)
        .is_some_and(|proc| proc.vfork_parent.is_some())
}

fn check_argument_size(argv: &[&str], envp: &[&str]) -> Result<(), Errno> {
    let mut total = 0usize;
    for arg in argv.iter().chain(envp.iter()) {
        if arg.len() > MAX_ARG_STRLEN {
            return Err(Errno::TooBig);
        }
        total = match total.checked_add(arg.len()) {
            Some(total) => total,
            None => return Err(Errno::TooBig),
        };
        if total > MAX_ARG_BYTES {
            return Err(Errno::TooBig);
        }
    }
    Ok(())
}
