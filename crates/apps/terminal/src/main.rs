//! Loadable `terminal.elf` app image.
//!
//! Linked at 0x5000_0000 as `ET_EXEC`; the kernel calls the exported
//! `rkos_app_exports` entry after mapping the image. The app builds its own
//! shell context (filesystem/version/sysinfo defaults) inside this binary.
#![no_std]
#![no_main]

rkos_app_rt::export_app!(
    rkos_app_terminal::TerminalApp,
    rkos_app_terminal::TerminalApp::new(rkos_app_terminal::default_context())
);
