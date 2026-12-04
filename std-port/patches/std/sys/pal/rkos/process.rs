//! Process spawning for the rkos PAL (`std::process`).
//!
//! # rkos process model
//!
//! rkos implements the Linux AArch64 process syscalls on top of a cooperative
//! scheduler:
//!
//! * `clone(SIGCHLD, stack = 0, ...)` clones the address space and registers
//!   the child. The child starts with `x0 = 0` and first runs when the parent
//!   blocks (for example in `wait4` or on a pipe read).
//! * `execve(path, argv, envp)` replaces the image and builds the Linux-style
//!   initial stack (`argc`/`argv`/`envp`/auxv), so a Rust `std` child receives
//!   its arguments and environment normally.
//! * `wait4(pid, status, 0)` runs/reaps the child and returns the encoded wait
//!   status (`exit code << 8`, or the signal number for a crash).
//!
//! # Descriptor-table limitation (important)
//!
//! The kernel currently has **one global `FileTableState`** shared by all
//! processes; `fork` does not clone it and `exec` does not apply `CLOEXEC`.
//! `dup2` in the child therefore also changes the parent's descriptors. The
//! PAL works around this:
//!
//! 1. the parent saves fds 0/1/2 with `dup(2)` before the clone,
//! 2. the child applies the requested `dup2` redirection and execs,
//! 3. after reaping the child, the parent restores 0/1/2 and closes the
//!    descriptors it created for the child (this is also what makes a pipe
//!    reader see EOF).
//!
//! Consequences, all documented in `docs/STD-PORT.md`:
//!
//! * `Command::output()` waits for the child **before** draining the pipes.
//!   The kernel pipe buffer is 64 KiB; a child writing more output blocks.
//! * `Child::kill` is unsupported (the syscall table has no `kill`).
//! * `current_dir` is unsupported (the kernel has no `chdir`/`getcwd`).
//! * `Stdio::from(File)` is unsupported (no `sys/fd` extraction on rkos).
//! * Do not print from the parent while a `Command` child that redirected
//!   stdout is still running: the parent's fd 1 points at the child's pipe
//!   until `wait()`/`try_wait()` restores it.
//!
//! The pure `argv`/`envp` construction lives in [`cmd_build`] and is tested on
//! the host (`std-port/host-tests`).

mod cmd_build;

use crate::collections::BTreeMap;
use crate::ffi::{CStr, CString, OsStr, OsString};
use crate::io;
use crate::num::NonZero;
use crate::path::Path;
use crate::process::StdioPipes;
use crate::sys::fs::File;
use crate::sys::pipe::{Pipe, pipe};
use crate::sys::process::{CommandEnv, CommandEnvs, CommandResolvedEnvs};
use crate::string::String;
use crate::vec::Vec;
use crate::{fmt, mem};
use rkos_sys::errno::Errno as SysErrno;
use rkos_sys::fs::{RawFd, close, dup, dup3, open};
use rkos_sys::{abi, nr, syscall};

/// Environment-variable key type used by the shared `CommandEnv` machinery.
pub use crate::ffi::OsString as EnvKey;

/// `SIGCHLD` (the exit signal stored in the low byte of `clone` flags).
const SIGCHLD: u64 = 17;
/// `WNOHANG`.
const WNOHANG: i32 = 1;
/// `SIGKILL` (only used for `Child::kill`, which the kernel does not implement).
const SIGKILL: i32 = 9;
/// Default search path when the child environment has no `PATH`.
const DEFAULT_PATH: &str = "/apps:/bin:/system:/system/bin";

/// Fallback device for `Stdio::Null`.
const DEV_NULL: &CStr = c"/dev/null";

////////////////////////////////////////////////////////////////////////////////
// Command
////////////////////////////////////////////////////////////////////////////////

/// A builder for spawning child processes.
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    env: CommandEnv,

    cwd: Option<OsString>,
    stdin: Option<Stdio>,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
}

/// How a child's standard stream should be set up.
#[derive(Debug)]
pub enum Stdio {
    /// Inherit the parent's descriptor.
    Inherit,
    /// Connect to `/dev/null`.
    Null,
    /// Create a pipe and expose the parent end as a `ChildPipe`.
    MakePipe,
    /// Use an already open descriptor (takes ownership of the pipe).
    Fd(Pipe),
    /// The parent's stdout.
    ParentStdout,
    /// The parent's stderr.
    ParentStderr,
    /// Use a file as the child's stream (not implemented on rkos).
    InheritFile(File),
}

/// One child-side end of a `Command` stdio setup.
enum ChildStdio {
    /// Keep the descriptor as it is.
    Inherit,
    /// A descriptor that already exists and must not be closed by the child.
    Explicit(RawFd),
    /// A descriptor created for the child; the parent closes it after reaping.
    Owned(RawFd),
}

/// Child-side descriptors for stdin/stdout/stderr.
struct ChildPipes {
    stdin: ChildStdio,
    stdout: ChildStdio,
    stderr: ChildStdio,
}

impl Command {
    /// Create a command for `program`.
    pub fn new(program: &OsStr) -> Command {
        Command {
            program: program.to_owned(),
            args: vec![program.to_owned()],
            env: Default::default(),
            cwd: None,
            stdin: None,
            stdout: None,
            stderr: None,
        }
    }

    /// Append one argument.
    pub fn arg(&mut self, arg: &OsStr) {
        self.args.push(arg.to_owned());
    }

    /// The environment changes (`env`, `env_clear`, ...).
    pub fn env_mut(&mut self) -> &mut CommandEnv {
        &mut self.env
    }

    /// Set the working directory (currently unsupported, see module docs).
    pub fn cwd(&mut self, dir: &OsStr) {
        self.cwd = Some(dir.to_owned());
    }

    /// Set the child's stdin.
    pub fn stdin(&mut self, stdin: Stdio) {
        self.stdin = Some(stdin);
    }

    /// Set the child's stdout.
    pub fn stdout(&mut self, stdout: Stdio) {
        self.stdout = Some(stdout);
    }

    /// Set the child's stderr.
    pub fn stderr(&mut self, stderr: Stdio) {
        self.stderr = Some(stderr);
    }

    /// The program path.
    pub fn get_program(&self) -> &OsStr {
        &self.program
    }

    /// Iterator over the arguments (without `argv[0]`).
    pub fn get_args(&self) -> CommandArgs<'_> {
        let mut iter = self.args.iter();
        iter.next();
        CommandArgs { iter }
    }

    /// Iterator over the environment overrides.
    pub fn get_envs(&self) -> CommandEnvs<'_> {
        self.env.iter()
    }

    /// Whether `env_clear` was called.
    pub fn get_env_clear(&self) -> bool {
        self.env.does_clear()
    }

    /// Resolved environment after applying all overrides.
    pub fn get_resolved_envs(&self) -> CommandResolvedEnvs {
        CommandResolvedEnvs::new(self.env.capture())
    }

    /// The requested working directory.
    pub fn get_current_dir(&self) -> Option<&Path> {
        self.cwd.as_deref().map(Path::new)
    }

    /// Spawn the child and return its handle plus the parent pipe ends.
    pub fn spawn(
        &mut self,
        default: Stdio,
        needs_stdin: bool,
    ) -> io::Result<(Process, StdioPipes)> {
        if self.cwd.is_some() {
            return Err(io::const_error!(
                io::ErrorKind::Unsupported,
                "current_dir is not supported: the rkos kernel has no chdir"
            ));
        }

        let mut saw_nul = false;
        let argv = cmd_build::argv(&self.program, &self.args[1..], &mut saw_nul);
        let envp = cmd_build::envp(self.env.capture(), &mut saw_nul);
        if saw_nul {
            return Err(io::const_error!(
                io::ErrorKind::InvalidInput,
                "nul byte found in provided data"
            ));
        }

        let program = self.resolve_program()?;
        let (ours, theirs, child_fds) = self.setup_io(default, needs_stdin)?;
        let saved = match save_stdio() {
            Ok(saved) => saved,
            Err(error) => {
                for fd in child_fds {
                    let _ = close(fd);
                }
                return Err(error);
            }
        };

        // SAFETY: `clone` with stack = 0 is fork(2) semantics; rkos requires
        // exactly this shape. The child returns here with PID 0.
        let pid = match unsafe {
            // SAFETY: fork semantics require a null stack and child TID pointer;
            // the child re-enters this function with PID 0.
            rkos_sys::process::clone(SIGCHLD, 0, core::ptr::null_mut(), 0, core::ptr::null_mut())
        } {
            Ok(pid) => pid,
            Err(error) => {
                restore_stdio(saved);
                for fd in child_fds {
                    let _ = close(fd);
                }
                return Err(sys_error(error));
            }
        };

        if pid == 0 {
            // --- child -----------------------------------------------------
            if let Err(error) = apply_child_stdio(&theirs) {
                let _ = rkos_sys::fs::write(2, b"rkos: child stdio setup failed\n");
                let _ = error;
                rkos_sys::process::exit_group(127);
            }
            let argv_ptrs = cmd_build::pointer_array(&argv);
            let envp_ptrs = cmd_build::pointer_array(&envp);
            // SAFETY: the pointer arrays and strings stay alive for the call;
            // `execve` copies them into the new image.
            let result = unsafe {
                rkos_sys::process::execve(&program, argv_ptrs.as_ptr(), envp_ptrs.as_ptr())
            };
            let message = match result {
                Ok(()) => "rkos: execve returned unexpectedly\n",
                Err(_) => "rkos: execve failed\n",
            };
            let _ = rkos_sys::fs::write(2, message.as_bytes());
            rkos_sys::process::exit_group(127);
        }

        // --- parent --------------------------------------------------------
        Ok((
            Process {
                pid: pid as u32,
                status: None,
                saved: Some(saved),
                child_fds,
            },
            ours,
        ))
    }

    /// Resolve `program` to an absolute path (basic `PATH` search).
    fn resolve_program(&self) -> io::Result<CString> {
        let bytes = self.program.as_encoded_bytes();
        if bytes.contains(&b'/') {
            return CString::new(bytes).map_err(|_| {
                io::const_error!(io::ErrorKind::InvalidInput, "nul byte in program path")
            });
        }
        let path = self
            .env
            .capture()
            .get(OsStr::new("PATH"))
            .map(|value| String::from_utf8_lossy(value.as_encoded_bytes()).into_owned())
            .unwrap_or_else(|| DEFAULT_PATH.to_string());
        let name = String::from_utf8_lossy(bytes);
        for dir in path.split(':') {
            if dir.is_empty() {
                continue;
            }
            let candidate = format!("{dir}/{name}");
            let Ok(candidate_c) = CString::new(candidate.as_bytes()) else {
                continue;
            };
            if let Ok(fd) = open(&candidate_c, abi::O_RDONLY, 0) {
                let _ = close(fd);
                return Ok(candidate_c);
            }
        }
        Err(io::const_error!(
            io::ErrorKind::NotFound,
            "program not found in PATH"
        ))
    }

    /// Build the parent/child descriptor sets.
    fn setup_io(
        &self,
        default: Stdio,
        needs_stdin: bool,
    ) -> io::Result<(StdioPipes, ChildPipes, Vec<RawFd>)> {
        let null = Stdio::Null;
        let default_stdin = if needs_stdin { &default } else { &null };
        let stdin = self.stdin.as_ref().unwrap_or(default_stdin);
        let stdout = self.stdout.as_ref().unwrap_or(&default);
        let stderr = self.stderr.as_ref().unwrap_or(&default);

        let mut child_fds = Vec::new();
        let (their_stdin, our_stdin) = stdin.to_child_stdio(true, &mut child_fds)?;
        let (their_stdout, our_stdout) = stdout.to_child_stdio(false, &mut child_fds)?;
        let (their_stderr, our_stderr) = stderr.to_child_stdio(false, &mut child_fds)?;

        Ok((
            StdioPipes {
                stdin: our_stdin,
                stdout: our_stdout,
                stderr: our_stderr,
            },
            ChildPipes {
                stdin: their_stdin,
                stdout: their_stdout,
                stderr: their_stderr,
            },
            child_fds,
        ))
    }
}

impl Stdio {
    /// Convert one `Stdio` into the child descriptor and optional parent pipe.
    fn to_child_stdio(
        &self,
        readable: bool,
        child_fds: &mut Vec<RawFd>,
    ) -> io::Result<(ChildStdio, Option<Pipe>)> {
        match self {
            Stdio::Inherit => Ok((ChildStdio::Inherit, None)),
            Stdio::ParentStdout => Ok((ChildStdio::Explicit(1), None)),
            Stdio::ParentStderr => Ok((ChildStdio::Explicit(2), None)),
            Stdio::Fd(pipe) => Ok((ChildStdio::Explicit(pipe.as_raw_fd()), None)),
            Stdio::InheritFile(_) => Err(io::const_error!(
                io::ErrorKind::Unsupported,
                "Stdio::from(File) is not supported on rkos"
            )),
            Stdio::Null => {
                let fd = open(DEV_NULL, abi::O_RDWR, 0).map_err(sys_error)?;
                child_fds.push(fd);
                Ok((ChildStdio::Owned(fd), None))
            }
            Stdio::MakePipe => {
                let (reader, writer) = pipe()?;
                let (child, ours) = if readable {
                    (writer, reader)
                } else {
                    (reader, writer)
                };
                let fd = child.as_raw_fd();
                mem::forget(child);
                child_fds.push(fd);
                Ok((ChildStdio::Owned(fd), Some(ours)))
            }
        }
    }
}

impl From<Pipe> for Stdio {
    fn from(pipe: Pipe) -> Stdio {
        Stdio::Fd(pipe)
    }
}

impl From<File> for Stdio {
    fn from(file: File) -> Stdio {
        Stdio::InheritFile(file)
    }
}

impl From<io::Stdout> for Stdio {
    fn from(_: io::Stdout) -> Stdio {
        Stdio::ParentStdout
    }
}

impl From<io::Stderr> for Stdio {
    fn from(_: io::Stderr) -> Stdio {
        Stdio::ParentStderr
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            let mut debug = f.debug_struct("Command");
            debug.field("program", &self.program).field("args", &self.args);
            if !self.env.is_unchanged() {
                debug.field("env", &self.env);
            }
            if self.cwd.is_some() {
                debug.field("cwd", &self.cwd);
            }
            if self.stdin.is_some() {
                debug.field("stdin", &self.stdin);
            }
            if self.stdout.is_some() {
                debug.field("stdout", &self.stdout);
            }
            if self.stderr.is_some() {
                debug.field("stderr", &self.stderr);
            }
            debug.finish()
        } else {
            if let Some(ref cwd) = self.cwd {
                write!(f, "cd {cwd:?} && ")?;
            }
            if self.env.does_clear() {
                write!(f, "env -i ")?;
            }
            write!(f, "{:?}", self.args[0])?;
            for arg in &self.args[1..] {
                write!(f, " {:?}", arg)?;
            }
            Ok(())
        }
    }
}

////////////////////////////////////////////////////////////////////////////////
// Process
////////////////////////////////////////////////////////////////////////////////

/// A handle to a spawned child.
pub struct Process {
    pid: u32,
    status: Option<ExitStatus>,
    saved: Option<[RawFd; 3]>,
    /// Descriptors created for the child; closed after the child is reaped.
    child_fds: Vec<RawFd>,
}

impl Process {
    /// The child's PID.
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// Terminate the child.
    ///
    /// The rkos syscall table does not dispatch `kill(2)`, so this reports
    /// `Unsupported` instead of pretending to work.
    pub fn kill(&mut self) -> io::Result<()> {
        match rkos_sys::process::kill(self.pid as i32, SIGKILL) {
            Ok(()) => Ok(()),
            Err(error) => Err(sys_error(error)),
        }
    }

    /// Wait for the child and return its exit status.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.status {
            return Ok(status);
        }
        loop {
            let mut raw: i32 = 0;
            // SAFETY: `raw` is a valid writable `i32` for the syscall.
            let ret = unsafe {
                syscall::syscall4(
                    nr::WAIT4,
                    self.pid as usize,
                    &mut raw as *mut i32 as usize,
                    0,
                    0,
                )
            };
            if ret < 0 {
                let error = raw_errno(ret);
                if error == SysErrno::EINTR {
                    continue;
                }
                return Err(sys_error(error));
            }
            let status = ExitStatus::new(raw);
            self.status = Some(status);
            self.finish();
            return Ok(status);
        }
    }

    /// Reap the child if it has already exited (`WNOHANG`).
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        let mut raw: i32 = 0;
        // SAFETY: see `wait`.
        let ret = unsafe {
            syscall::syscall4(
                nr::WAIT4,
                self.pid as usize,
                &mut raw as *mut i32 as usize,
                WNOHANG as usize,
                0,
            )
        };
        if ret < 0 {
            return Err(sys_error(raw_errno(ret)));
        }
        if ret == 0 {
            return Ok(None);
        }
        let status = ExitStatus::new(raw);
        self.status = Some(status);
        self.finish();
        Ok(Some(status))
    }

    /// Restore the parent's stdio and close child-only descriptors.
    fn finish(&mut self) {
        if let Some(saved) = self.saved.take() {
            restore_stdio(saved);
        }
        for fd in self.child_fds.drain(..) {
            let _ = close(fd);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The child may still be running; this only repairs the parent's
        // descriptor table (see the module docs).
        self.finish();
    }
}

////////////////////////////////////////////////////////////////////////////////
// Exit status
////////////////////////////////////////////////////////////////////////////////

/// The exit status of a child (`wait4` encoding).
#[derive(PartialEq, Eq, Clone, Copy, Debug, Default)]
pub struct ExitStatus(i32);

impl ExitStatus {
    /// Wrap a raw wait status.
    pub fn new(status: i32) -> ExitStatus {
        ExitStatus(status)
    }

    /// `Ok(())` for a successful exit, `Err` otherwise.
    pub fn exit_ok(&self) -> Result<(), ExitStatusError> {
        if self.0 & 0x7f == 0 && (self.0 >> 8) & 0xff == 0 {
            Ok(())
        } else {
            match NonZero::new(self.0) {
                Some(raw) => Err(ExitStatusError(raw)),
                None => Ok(()),
            }
        }
    }

    /// The exit code, or `None` for a signal/crash.
    pub fn code(&self) -> Option<i32> {
        if self.0 & 0x7f == 0 {
            Some((self.0 >> 8) & 0xff)
        } else {
            None
        }
    }

    /// The terminating signal, or `None` for a normal exit.
    pub fn signal(&self) -> Option<i32> {
        let signal = self.0 & 0x7f;
        if signal == 0 { None } else { Some(signal) }
    }

    /// Whether the process produced a core dump.
    pub fn core_dumped(&self) -> bool {
        self.0 & 0x80 != 0
    }

    /// The signal that stopped the process (`WIFSTOPPED`).
    pub fn stopped_signal(&self) -> Option<i32> {
        if self.0 & 0xff == 0x7f {
            Some((self.0 >> 8) & 0xff)
        } else {
            None
        }
    }

    /// Whether the process was continued (`WIFCONTINUED`).
    pub fn continued(&self) -> bool {
        self.0 == 0xffff
    }

    /// The raw wait status.
    pub fn into_raw(&self) -> i32 {
        self.0
    }
}

impl From<i32> for ExitStatus {
    fn from(status: i32) -> ExitStatus {
        ExitStatus(status)
    }
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(code) = self.code() {
            write!(f, "exit status: {code}")
        } else if let Some(signal) = self.signal() {
            write!(f, "signal: {signal}")
        } else {
            write!(f, "exit status: unknown ({:#x})", self.0)
        }
    }
}

/// A non-successful exit status.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExitStatusError(NonZero<i32>);

impl From<ExitStatusError> for ExitStatus {
    fn from(error: ExitStatusError) -> ExitStatus {
        ExitStatus(error.0.get())
    }
}

impl ExitStatusError {
    /// The non-zero exit code, or `None` for a signal.
    pub fn code(self) -> Option<NonZero<i32>> {
        let raw = self.0.get();
        if raw & 0x7f == 0 {
            NonZero::new((raw >> 8) & 0xff)
        } else {
            None
        }
    }
}

/// Exit code passed to the runtime (`std::process::ExitCode`).
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub struct ExitCode(u8);

impl ExitCode {
    /// Success (`0`).
    pub const SUCCESS: ExitCode = ExitCode(0);
    /// Failure (`1`).
    pub const FAILURE: ExitCode = ExitCode(1);

    /// The numeric code.
    pub fn as_i32(&self) -> i32 {
        self.0 as i32
    }
}

impl From<u8> for ExitCode {
    fn from(code: u8) -> Self {
        Self(code)
    }
}

/// Iterator over `Command::get_args()`.
pub struct CommandArgs<'a> {
    iter: crate::slice::Iter<'a, OsString>,
}

impl<'a> Iterator for CommandArgs<'a> {
    type Item = &'a OsStr;

    fn next(&mut self) -> Option<&'a OsStr> {
        self.iter.next().map(|os| &**os)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl<'a> ExactSizeIterator for CommandArgs<'a> {
    fn len(&self) -> usize {
        self.iter.len()
    }

    fn is_empty(&self) -> bool {
        self.iter.is_empty()
    }
}

impl<'a> fmt::Debug for CommandArgs<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter.clone()).finish()
    }
}

/// The parent end of a child stdio pipe.
pub type ChildPipe = Pipe;

/// The PID of the current process.
pub fn getpid() -> u32 {
    rkos_sys::process::getpid() as u32
}

/// Drain both child output pipes into the given buffers.
pub fn read_output(
    out: Pipe,
    stdout: &mut Vec<u8>,
    err: Pipe,
    stderr: &mut Vec<u8>,
) -> io::Result<()> {
    out.read_to_end(stdout)?;
    err.read_to_end(stderr)?;
    Ok(())
}

/// Spawn `cmd`, wait for it and collect stdout/stderr.
///
/// Unlike the Unix implementation this waits **before** draining the pipes:
/// with the kernel's shared descriptor table the child's pipe write end is
/// only closed when the parent reaps it. The 64 KiB pipe buffer bounds the
/// amount of output this supports; see the module docs.
pub fn output(cmd: &mut Command) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let (mut process, mut pipes) = cmd.spawn(Stdio::MakePipe, false)?;
    drop(pipes.stdin.take());
    let status = process.wait()?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(out) = pipes.stdout.take() {
        out.read_to_end(&mut stdout)?;
    }
    if let Some(err) = pipes.stderr.take() {
        err.read_to_end(&mut stderr)?;
    }
    Ok((status, stdout, stderr))
}

////////////////////////////////////////////////////////////////////////////////
// Helpers
////////////////////////////////////////////////////////////////////////////////

/// Apply the child-side descriptor redirection.
fn apply_child_stdio(pipes: &ChildPipes) -> io::Result<()> {
    for (target, stdio) in [
        (0, &pipes.stdin),
        (1, &pipes.stdout),
        (2, &pipes.stderr),
    ] {
        match stdio {
            ChildStdio::Inherit => {}
            ChildStdio::Explicit(fd) | ChildStdio::Owned(fd) => {
                if *fd != target {
                    dup3(*fd, target, 0).map_err(sys_error)?;
                }
            }
        }
    }
    Ok(())
}

/// Duplicate the parent's standard descriptors.
fn save_stdio() -> io::Result<[RawFd; 3]> {
    let mut saved = [-1; 3];
    for (target, slot) in saved.iter_mut().enumerate() {
        match dup(target as RawFd) {
            Ok(fd) => *slot = fd,
            Err(error) => {
                restore_stdio(saved);
                return Err(sys_error(error));
            }
        }
    }
    Ok(saved)
}

/// Restore fds 0/1/2 from a `save_stdio` snapshot and close the copies.
fn restore_stdio(saved: [RawFd; 3]) {
    for (target, fd) in saved.iter().enumerate() {
        if *fd >= 0 {
            let _ = dup3(*fd, target as RawFd, 0);
            let _ = close(*fd);
        }
    }
}

/// Decode a raw negative syscall result into an `Errno`.
fn raw_errno(ret: i64) -> SysErrno {
    SysErrno::from_raw((-ret) as i32)
}

/// Translate an rkos `Errno` into `std::io::Error`, mapping `ENOSYS` to
/// `Unsupported`.
fn sys_error(error: SysErrno) -> io::Error {
    if error == SysErrno::ENOSYS {
        io::const_error!(io::ErrorKind::Unsupported, "syscall not implemented by rkos")
    } else {
        io::Error::from_raw_os_error(error.raw())
    }
}
