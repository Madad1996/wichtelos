//! rkos terminal: platform-independent line editor, shell and command set.
//!
//! This crate contains no hardware or firmware access. The bootloader supplies a
//! [`io::TextIo`] implementation; the kernel will supply its own later.
#![no_std]

extern crate alloc;

pub mod clock;
pub mod commands;
pub mod fetch;
pub mod fs;
pub mod io;
pub mod line;
pub mod log;
pub mod mount;
pub mod pkgmgr;
pub mod ramfs;
pub mod rofs;
pub mod shell;
#[cfg(feature = "surface")]
pub mod surface;
pub mod tools;

pub use fetch::SysInfo;
pub use fs::{resolve_path, ShellFs, Vfs};
pub use io::{Key, TextIo};
pub use line::LineEditor;
pub use mount::{Mount, MountError, MountFs};
pub use ramfs::RamFs;
pub use rofs::ReadOnlyFs;
pub use shell::{banner, Command, ExecError, RebootError, Shell, ShellContext, VERSION};
pub use tools::Tool;

/// Terminal session: owns the line editor and the shell, drives the main loop.
pub struct Session<'a> {
    io: &'a mut dyn TextIo,
    editor: LineEditor,
    shell: Shell,
}

impl<'a> Session<'a> {
    pub fn new(io: &'a mut dyn TextIo, context: ShellContext) -> Self {
        let mut shell = Shell::new(context);
        shell.init();
        let mut editor = LineEditor::new();
        shell.set_completions_from_commands(&mut editor);
        Self { io, editor, shell }
    }

    /// Run the read-eval-print loop forever.
    pub fn run(mut self) -> ! {
        fetch::render(self.io, &self.shell.ctx);
        loop {
            // Refresh command + tool completions before each prompt so a new
            // ELF in /apps is offered immediately.
            self.shell.set_completions_from_commands(&mut self.editor);
            // Keep the editor's redraw in sync with the current prompt.
            let prompt = self.shell.prompt();
            self.editor.set_prompt(&prompt);
            self.shell.render_prompt(self.io);
            let Self { io, editor, shell } = &mut self;
            let mut complete =
                |line: &str, token: &str, first: bool| shell.complete_at(line, token, first);
            match editor.read_line_with(&mut **io, &mut complete) {
                Some(line) => {
                    if !line.trim().is_empty() {
                        let Self { io, shell, .. } = &mut self;
                        shell.execute_line(&mut **io, &line);
                    }
                }
                None => continue,
            }
        }
    }
}
