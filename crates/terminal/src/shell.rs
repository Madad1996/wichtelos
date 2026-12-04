//! Shell framework: command table, prompt, line execution and the `cd` built-in.
//!
//! Commands live in [`crate::commands`] as plain functions over
//! [`ShellContext`]; [`Command`] is the descriptor that ties a name, help text
//! and function pointer together. [`Shell::execute_line`] parses a line into
//! arguments (honouring simple double quotes), looks the command up in the
//! table and calls it. `cd` is a built-in of the shell itself because it needs
//! to validate the target against the filesystem.
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::commands::COMMANDS;
use crate::fs::ShellFs;
use crate::io::{write_str, TextIo};
use crate::line::LineEditor;
use crate::tools::Tool;

/// Shell version reported by the banner and `version`.
pub const VERSION: &str = "0.1.0";

/// Default search path for automatically detected tools.
///
/// `/apps` holds the system-package apps; `/disk/bin` holds programs that live
/// on the writable data disk (BusyBox, see `scripts/populate-data-disk.sh`).
/// `/apps` wins when a name exists in both. System programs (`/system`) and
/// other data dirs (`/disk/apps`) still need an explicit `run <path>`.
pub const DEFAULT_SEARCH_PATHS: &[&str] = &["/apps", "/disk/bin"];

/// Spawn error reported by [`Exec`] (mirrors the relevant `execve` errnos).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecError {
    /// `ENOENT`: the path does not exist.
    NotFound,
    /// `ENOEXEC`: not a loadable ELF / wrong entry.
    NotExecutable,
    /// `EACCES`: execution not permitted.
    PermissionDenied,
    /// `EISDIR`: the path is a directory.
    IsDirectory,
    /// Any other errno (negative Linux error code).
    Other(i32),
}

impl ExecError {
    /// Shell message including the errno token.
    pub fn as_str(self) -> &'static str {
        match self {
            ExecError::NotFound => "ENOENT (nicht gefunden)",
            ExecError::NotExecutable => "ENOEXEC (kein ELF-Programm)",
            ExecError::PermissionDenied => "EACCES (keine Ausfuehrungsrechte)",
            ExecError::IsDirectory => "EISDIR (ist ein Verzeichnis)",
            ExecError::Other(_) => "EIO (Start fehlgeschlagen)",
        }
    }

    /// Map a negative Linux errno (`-ENOENT`, `-ENOEXEC`, ...).
    pub fn from_errno(errno: i32) -> Self {
        match errno {
            -2 => ExecError::NotFound,
            -8 => ExecError::NotExecutable,
            -13 => ExecError::PermissionDenied,
            -21 => ExecError::IsDirectory,
            other => ExecError::Other(other),
        }
    }
}

/// Platform hook to start an external program (execve).
///
/// The kernel/process supplies this; without it (`None`) external commands
/// report `exec: Prozess-API nicht verfuegbar`. Implementations must be safe to
/// share (`Sync`), so a stateless adapter or one with interior locking fits.
pub trait Exec: Sync {
    /// Run `path` with `args`; `Ok(exit_code)` after a successful spawn,
    /// `Err(ExecError)` when `execve` itself failed (ENOENT/ENOEXEC/...).
    fn run(&self, path: &str, args: &[&str]) -> Result<i32, ExecError>;
}

/// Why a [`ShellContext::ping`] request did not produce a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PingError {
    /// `ENODEV`: the machine has no network interface.
    NoNet,
    /// `ETIMEDOUT`: no echo reply within the timeout.
    Timeout,
    /// `ENOSYS`: the platform has no ping syscall.
    Unsupported,
    /// Any other negative errno.
    Failed(i32),
}

impl PingError {
    pub fn as_str(self) -> &'static str {
        match self {
            PingError::NoNet => "kein Netzwerk (ENODEV)",
            PingError::Timeout => "Zeitueberschreitung (ETIMEDOUT)",
            PingError::Unsupported => "nicht unterstuetzt (ENOSYS)",
            PingError::Failed(_) => "Syscall fehlgeschlagen",
        }
    }

    /// Map a negative Linux errno (`-ENODEV`, `-ETIMEDOUT`, ...).
    pub fn from_errno(errno: i32) -> Self {
        match errno {
            -19 => PingError::NoNet,
            -110 => PingError::Timeout,
            -38 => PingError::Unsupported,
            other => PingError::Failed(other),
        }
    }
}

/// Why a [`ShellContext::reboot`] request did not restart the machine.
///
/// A successful restart never returns, so the hook only ever returns when it
/// failed; the shell then prints the reason instead of a generic fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebootError {
    /// `ENOSYS`: the platform has no reboot system call.
    Unsupported,
    /// `EPERM`/`EACCES`: not allowed to restart.
    Denied,
    /// Any other negative errno.
    Failed(i32),
}

impl RebootError {
    pub fn as_str(self) -> &'static str {
        match self {
            RebootError::Unsupported => "nicht unterstuetzt (ENOSYS)",
            RebootError::Denied => "keine Berechtigung (EPERM)",
            RebootError::Failed(_) => "Syscall fehlgeschlagen",
        }
    }

    /// Map a negative Linux errno (`-ENOSYS`, `-EPERM`, ...).
    pub fn from_errno(errno: i32) -> Self {
        match errno {
            -38 => RebootError::Unsupported,
            -1 | -13 => RebootError::Denied,
            other => RebootError::Failed(other),
        }
    }
}

/// One entry of the shell command table.
///
/// `run` receives the output sink, the mutable shell state and the arguments
/// *without* the command name (`help foo` => `cmd_help(io, ctx, &["foo"])`).
pub struct Command {
    pub name: &'static str,
    pub usage: &'static str,
    pub summary: &'static str,
    pub run: fn(&mut dyn TextIo, &mut ShellContext, &[&str]),
}

/// Global, mutable shell state shared with commands.
#[derive(Clone)]
pub struct ShellContext {
    /// Shell filesystem: RAMFS (kernel/bootloader) or a VFS syscall facade.
    pub fs: ShellFs,
    /// Read-only initramfs view, when the platform provides one.
    ///
    /// It is consulted before [`Self::fs`], so paths that exist in the
    /// userland image (`/bin`, `/etc`, ...) are visible to `ls`, `cat` and
    /// `cd`. Writing to them is refused. `None` on platforms without an
    /// initramfs (e.g. the UEFI bootloader).
    pub initramfs: Option<&'static dyn crate::rofs::ReadOnlyFs>,
    /// Writable platform mounts (e.g. `/disk`), consulted before everything else.
    ///
    /// The mount with the longest matching prefix wins and shadows both the
    /// initramfs and the RAMFS below its prefix. Empty when nothing is mounted.
    pub mounts: &'static [crate::mount::Mount],
    /// Current working directory, always absolute and normalised.
    pub cwd: String,
    /// Boot timestamp in milliseconds (for `uptime`).
    pub boot_ts_ms: u64,
    /// Kernel/loader command line, if any.
    pub cmdline: String,
    /// Version string shown by `version`.
    pub version: &'static str,
    /// Reboot hook supplied by the platform (bootloader/process).
    ///
    /// A successful restart never returns; `Err` means the syscall failed and
    /// the shell prints the reason (`reboot: nicht unterstuetzt (ENOSYS)`).
    pub reboot: Option<fn() -> Result<(), RebootError>>,
    /// ICMP echo hook supplied by the platform (kernel network stack).
    ///
    /// Returns the round-trip time in milliseconds; `Err` carries the reason
    /// the shell prints instead of a number.
    pub ping: Option<fn([u8; 4], u64) -> Result<u64, PingError>>,
    /// Optional real-time clock hook supplied by the platform.
    ///
    /// Deprecated by [`Self::now_epoch`]; still used as a fallback so the UEFI
    /// bootloader can report the firmware time without an epoch source.
    pub now: Option<fn() -> crate::commands::DateInfo>,
    /// Wall clock: seconds since the Unix epoch, 0 when there is no RTC.
    ///
    /// The kernel sets this from its clock driver (Hermes/Helios). `date`
    /// treats a 0 return as "keine RTC" and prints the uptime instead.
    pub now_epoch: fn() -> u64,
    /// Monotonic uptime in milliseconds; 0 means "ask `TextIo::uptime_ms()`".
    pub uptime_ms: fn() -> u64,
    /// Fixed offset from UTC in minutes used by `date` and `tz`.
    pub utc_offset_minutes: i32,
    /// Short time-zone label from the config (empty = derive from the offset).
    pub tz_label: &'static str,
    /// 24-hour clock (`false` renders 12-hour AM/PM).
    pub clock_24h: bool,
    /// Directories searched for automatically detected ELF tools.
    ///
    /// Default [`DEFAULT_SEARCH_PATHS`] (`/apps`, `/disk/bin`). A command
    /// `foo` resolves to `foo`/`foo.elf` in these directories; built-ins
    /// always win.
    pub search_paths: &'static [&'static str],
    /// Process API used to start external tools; `None` when unavailable.
    pub exec: Option<&'static dyn Exec>,
    /// Kernel log device (`/dev/kmsg`) for `rklog`; `None` when unavailable.
    pub kmsg: Option<&'static dyn crate::log::Kmsg>,
    /// Facts shown by `fetch` on boot and on demand.
    pub sysinfo: crate::fetch::SysInfo,
}

impl ShellContext {
    pub fn new(boot_ts_ms: u64, cmdline: String) -> Self {
        Self {
            fs: ShellFs::default(),
            initramfs: None,
            mounts: &[],
            cwd: String::from("/"),
            boot_ts_ms,
            cmdline,
            version: VERSION,
            reboot: None,
            ping: None,
            now: None,
            now_epoch: zero_u64,
            uptime_ms: zero_u64,
            utc_offset_minutes: 0,
            tz_label: "",
            clock_24h: true,
            search_paths: DEFAULT_SEARCH_PATHS,
            exec: None,
            kmsg: None,
            sysinfo: crate::fetch::SysInfo::new(),
        }
    }

    /// Shell context over a userland VFS (process terminal).
    ///
    /// The RAMFS/initramfs/mount overlay is disabled: every path goes through
    /// `vfs` (open/read/write/getdents64 behind the scenes). The platform sets
    /// the remaining syscall hooks (`now_epoch`, `uptime_ms`, `reboot`, `exec`)
    /// afterwards.
    pub fn new_process(vfs: &'static dyn crate::fs::Vfs) -> Self {
        let mut ctx = Self::new(0, String::new());
        ctx.fs = ShellFs::vfs(vfs);
        ctx.initramfs = None;
        ctx.mounts = &[];
        ctx
    }

    /// Mounted writable filesystem with the longest matching prefix, if any.
    pub fn find_mount(&self, path: &str) -> Option<&'static crate::mount::Mount> {
        crate::mount::find_mount(self.mounts, path)
    }
}

impl Default for ShellContext {
    fn default() -> Self {
        Self::new(0, String::new())
    }
}

/// Default clock hook: "no source", i.e. zero.
fn zero_u64() -> u64 {
    0
}

/// The shell: shell state plus the static command table from `commands.rs`.
pub struct Shell {
    pub ctx: ShellContext,
    pub commands: &'static [Command],
}

impl Shell {
    pub fn new(ctx: ShellContext) -> Self {
        Self {
            ctx,
            commands: COMMANDS,
        }
    }

    /// Reset transient state: the working directory starts at `/`.
    pub fn init(&mut self) {
        self.ctx.cwd = String::from("/");
    }

    /// Names of all usable commands (table, built-ins and discovered tools).
    pub fn command_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.commands.iter().map(|c| String::from(c.name)).collect();
        // `cd` may be provided by the table; only add it when it is missing so
        // Tab completion never sees duplicates.
        if !names.iter().any(|name| name == "cd") {
            names.push(String::from("cd"));
        }
        for tool in crate::tools::discover(&self.ctx) {
            if !names.iter().any(|name| name == &tool.name) {
                names.push(tool.name);
            }
        }
        names.sort();
        names.dedup();
        names
    }

    /// Tab-completion for the line editor.
    ///
    /// The first word completes command/tool names; arguments of `cat`, `cd`
    /// and `run` complete paths (directories get a trailing `/`), `which` and
    /// `type` complete command names.
    pub fn complete_at(&self, line: &str, token: &str, first: bool) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if first {
            for name in self.command_names() {
                if name.starts_with(token) {
                    out.push(name);
                }
            }
            return out;
        }
        let command = line.split_whitespace().next().unwrap_or("");
        match command {
            "run" => {
                let mut out = crate::tools::complete_entries(&self.ctx, token, false);
                if !token.contains('/') {
                    for tool in crate::tools::discover(&self.ctx) {
                        if tool.name.starts_with(token) {
                            out.push(tool.name);
                        }
                    }
                }
                out.sort();
                out.dedup();
                out
            }
            "cat" => crate::tools::complete_entries(&self.ctx, token, false),
            "cd" => crate::tools::complete_entries(&self.ctx, token, true),
            "which" | "type" => {
                for name in self.command_names() {
                    if name.starts_with(token) {
                        out.push(name);
                    }
                }
                out
            }
            _ => out,
        }
    }

    /// Hand the command names to the line editor for Tab completion.
    pub fn set_completions_from_commands(&self, editor: &mut LineEditor) {
        editor.set_completions(self.command_names());
    }

    /// The prompt string, e.g. `rkos:/> `.
    pub fn prompt(&self) -> String {
        format!("rkos:{}> ", self.ctx.cwd)
    }

    /// Write the prompt to the terminal.
    pub fn render_prompt(&mut self, io: &mut dyn TextIo) {
        let prompt = self.prompt();
        write_str(io, &prompt);
    }

    /// Parse and run one line.
    pub fn execute_line(&mut self, io: &mut dyn TextIo, line: &str) {
        let tokens = split_args(line);
        if tokens.is_empty() {
            return;
        }
        let name = tokens[0].as_str();
        let args: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();

        if name == "cd" && !self.commands.iter().any(|c| c.name == "cd") {
            // Fallback if the command table does not ship its own `cd`.
            self.builtin_cd(io, &args);
            return;
        }
        if let Some(command) = self.commands.iter().find(|c| c.name == name) {
            (command.run)(io, &mut self.ctx, &args);
            return;
        }

        // Automatic tools: `name` or `name.elf` in the search path.
        if let Some(tool) = crate::tools::find(&self.ctx, name) {
            run_program(io, &self.ctx, &tool, &args);
            return;
        }
        // Explicit paths outside the search path (`./tool`, `/system/tool`).
        if name.contains('/') {
            let path = if name.starts_with('/') {
                normalize_path(name)
            } else {
                normalize_path(&join_path(&self.ctx.cwd, name))
            };
            if crate::tools::is_dir(&self.ctx, &path) {
                write_str(io, name);
                write_str(io, ": ");
                write_str(io, ExecError::IsDirectory.as_str());
                write_str(io, "\r\n");
                return;
            }
            if !crate::tools::exists(&self.ctx, &path) {
                write_str(io, name);
                write_str(io, ": ");
                write_str(io, ExecError::NotFound.as_str());
                write_str(io, "\r\n");
                return;
            }
            if !crate::tools::is_elf_file(&self.ctx, &path) {
                write_str(io, name);
                write_str(io, ": ");
                write_str(io, ExecError::NotExecutable.as_str());
                write_str(io, "\r\n");
                return;
            }
            let tool = Tool {
                name: String::from(crate::tools::tool_name(basename(&path))),
                label: String::from(name),
                path,
            };
            run_program(io, &self.ctx, &tool, &args);
            return;
        }

        write_str(io, name);
        write_str(io, ": command not found (help)\r\n");
    }

    /// `cd` fallback: resolve and normalise the path, validate it via `RamFs`.
    ///
    /// Only used when the command table has no `cd` entry of its own.
    fn builtin_cd(&mut self, io: &mut dyn TextIo, args: &[&str]) {
        let raw = args.first().copied().unwrap_or("~");
        let target = if let Some(rest) = raw.strip_prefix("~/") {
            normalize_path(&format!("/home/{rest}"))
        } else if raw == "~" || raw.is_empty() {
            if self.ctx.fs.is_dir("/home") {
                String::from("/home")
            } else {
                String::from("/")
            }
        } else {
            normalize_path(&join_path(&self.ctx.cwd, raw))
        };
        if self.ctx.fs.is_dir(&target) {
            self.ctx.cwd = target;
        } else if self.ctx.fs.exists(&target) {
            write_str(io, "cd: ");
            write_str(io, &target);
            write_str(io, ": kein Verzeichnis\r\n");
        } else {
            write_str(io, "cd: ");
            write_str(io, &target);
            write_str(io, ": nicht gefunden\r\n");
        }
    }
}

/// Start an external tool through the platform process API.
pub(crate) fn run_program(io: &mut dyn TextIo, ctx: &ShellContext, tool: &Tool, args: &[&str]) {
    let Some(exec) = ctx.exec else {
        write_str(io, "exec: Prozess-API nicht verfuegbar\r\n");
        return;
    };
    match exec.run(&tool.path, args) {
        Ok(0) => {}
        Ok(code) => {
            write_str(io, &format!("{}: exit code {code}\r\n", tool.name));
        }
        Err(error) => {
            write_str(io, &format!("{}: {}\r\n", tool.name, error.as_str()));
        }
    }
}

/// File name of a path (`/apps/hello.elf` -> `hello.elf`).
fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Split a command line into arguments, honouring simple `"..."` quoting.
pub fn split_args(line: &str) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    let mut started = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quote = !in_quote;
                started = true;
            }
            '\\' if in_quote => match chars.peek() {
                Some('"') => {
                    current.push('"');
                    chars.next();
                }
                Some('\\') => {
                    current.push('\\');
                    chars.next();
                }
                _ => current.push('\\'),
            },
            c if c.is_whitespace() && !in_quote => {
                if started {
                    args.push(core::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// Join a possibly relative path onto the current working directory.
fn join_path(cwd: &str, path: &str) -> String {
    if path.starts_with('/') {
        String::from(path)
    } else if cwd == "/" {
        format!("/{path}")
    } else {
        format!("{cwd}/{path}")
    }
}

/// Collapse `.`, `..` and repeated slashes into a canonical absolute path.
fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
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
    let mut out = String::new();
    for part in parts {
        out.push('/');
        out.push_str(part);
    }
    out
}

/// Print the boot banner: version plus a pointer at `help`.
pub fn banner(io: &mut dyn TextIo) {
    write_str(io, "\r\n");
    write_str(io, "  rkos 0.1.0 - Rust OS fuer AArch64\r\n");
    write_str(
        io,
        "  Interaktives UEFI-Terminal. 'help' zeigt alle Kommandos.\r\n",
    );
    write_str(io, "\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    struct MockIo {
        out: Vec<u8>,
    }

    impl MockIo {
        fn new() -> Self {
            Self { out: Vec::new() }
        }

        fn output(&self) -> String {
            String::from_utf8_lossy(&self.out).into_owned()
        }
    }

    impl TextIo for MockIo {
        fn write(&mut self, bytes: &[u8]) {
            self.out.extend_from_slice(bytes);
        }

        fn poll_key(&mut self) -> Option<crate::io::Key> {
            None
        }
    }

    fn shell() -> Shell {
        let mut shell = Shell::new(ShellContext::new(0, String::new()));
        shell.init();
        shell
    }

    #[test]
    fn split_args_splits_on_whitespace() {
        assert_eq!(split_args("echo  a   b"), vec!["echo", "a", "b"]);
        assert_eq!(split_args("   "), Vec::<String>::new());
        assert_eq!(split_args(""), Vec::<String>::new());
    }

    #[test]
    fn split_args_honours_quotes_and_escapes() {
        assert_eq!(
            split_args("echo \"hello world\" x"),
            vec!["echo", "hello world", "x"]
        );
        assert_eq!(split_args("echo \"a b\"c"), vec!["echo", "a bc"]);
        assert_eq!(
            split_args("echo \"say \\\"hi\\\"\""),
            vec!["echo", "say \"hi\""]
        );
        assert_eq!(split_args("touch \"my file\""), vec!["touch", "my file"]);
    }

    #[test]
    fn normalize_path_handles_dot_and_dotdot() {
        assert_eq!(normalize_path("/home/../tmp/./x"), "/tmp/x");
        assert_eq!(normalize_path("//"), "/");
        assert_eq!(normalize_path("/../.."), "/");
        assert_eq!(normalize_path("/home/user/"), "/home/user");
    }

    #[test]
    fn join_path_builds_absolute_paths() {
        assert_eq!(join_path("/", "tmp"), "/tmp");
        assert_eq!(join_path("/home", "user"), "/home/user");
        assert_eq!(join_path("/home", "/tmp"), "/tmp");
    }

    #[test]
    fn prompt_shows_the_working_directory() {
        let mut shell = shell();
        let mut io = MockIo::new();
        shell.render_prompt(&mut io);
        assert_eq!(io.output(), "rkos:/> ");

        shell.ctx.cwd = String::from("/home");
        let mut io = MockIo::new();
        shell.render_prompt(&mut io);
        assert_eq!(io.output(), "rkos:/home> ");
    }

    #[test]
    fn unknown_command_reports_like_bash() {
        let mut shell = shell();
        let mut io = MockIo::new();
        shell.execute_line(&mut io, "foo bar");
        assert_eq!(io.output(), "foo: command not found (help)\r\n");
    }

    #[test]
    fn empty_line_does_nothing() {
        let mut shell = shell();
        let mut io = MockIo::new();
        shell.execute_line(&mut io, "   ");
        assert_eq!(io.output(), "");
    }

    #[test]
    fn cd_accepts_absolute_and_relative_paths() {
        let mut shell = shell();
        let mut io = MockIo::new();
        shell.execute_line(&mut io, "cd /");
        assert_eq!(shell.ctx.cwd, "/");
        assert_eq!(io.output(), "");

        shell.execute_line(&mut io, "cd /../..");
        assert_eq!(shell.ctx.cwd, "/");

        shell.execute_line(&mut io, "cd .");
        assert_eq!(shell.ctx.cwd, "/");
    }

    #[test]
    fn cd_rejects_unknown_directories() {
        let mut shell = shell();
        let mut io = MockIo::new();
        shell.execute_line(&mut io, "cd /definitely/missing");
        assert_eq!(shell.ctx.cwd, "/");
        assert!(
            io.output().starts_with("cd: /definitely/missing: "),
            "unexpected output {:?}",
            io.output()
        );
    }

    #[test]
    fn cd_into_existing_directory_when_available() {
        let mut shell = shell();
        let mut io = MockIo::new();
        // The stock RAMFS provides /home and /tmp.
        if shell.ctx.fs.is_dir("/home") {
            shell.execute_line(&mut io, "cd home");
            assert_eq!(shell.ctx.cwd, "/home");

            shell.execute_line(&mut io, "cd ..");
            assert_eq!(shell.ctx.cwd, "/");

            shell.execute_line(&mut io, "cd ~");
            assert_eq!(shell.ctx.cwd, "/home");
        }
    }

    #[test]
    fn builtin_cd_fallback_when_the_table_has_no_cd() {
        let mut shell = Shell {
            ctx: ShellContext::new(0, String::new()),
            commands: &[],
        };
        shell.init();
        let mut io = MockIo::new();

        shell.execute_line(&mut io, "cd /");
        assert_eq!(shell.ctx.cwd, "/");

        shell.execute_line(&mut io, "cd /home");
        if shell.ctx.fs.is_dir("/home") {
            assert_eq!(shell.ctx.cwd, "/home");
            shell.execute_line(&mut io, "cd ..");
            assert_eq!(shell.ctx.cwd, "/");
        }

        shell.execute_line(&mut io, "cd /definitely/missing");
        assert_eq!(shell.ctx.cwd, "/");
        assert!(
            io.output()
                .ends_with("cd: /definitely/missing: nicht gefunden\r\n"),
            "unexpected output {:?}",
            io.output()
        );
    }

    #[test]
    fn completions_include_builtins_and_table_entries() {
        let shell = shell();
        let names = shell.command_names();
        assert!(names.contains(&String::from("cd")));
        for command in shell.commands {
            assert!(
                names.contains(&String::from(command.name)),
                "missing {}",
                command.name
            );
        }
    }

    #[test]
    fn exec_errors_map_linux_errnos_and_messages() {
        assert_eq!(ExecError::from_errno(-2), ExecError::NotFound);
        assert_eq!(ExecError::from_errno(-8), ExecError::NotExecutable);
        assert_eq!(ExecError::from_errno(-13), ExecError::PermissionDenied);
        assert_eq!(ExecError::from_errno(-21), ExecError::IsDirectory);
        assert_eq!(ExecError::from_errno(-5), ExecError::Other(-5));
        assert!(ExecError::NotFound.as_str().starts_with("ENOENT"));
        assert!(ExecError::NotExecutable.as_str().starts_with("ENOEXEC"));
    }

    #[test]
    fn banner_mentions_version_and_help() {
        let mut io = MockIo::new();
        banner(&mut io);
        let out = io.output();
        assert!(out.contains("rkos 0.1.0 - Rust OS fuer AArch64"));
        assert!(out.contains("help"));
        assert!(out.ends_with("\r\n"));
    }
}
