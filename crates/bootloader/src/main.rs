//! rkos UEFI bootloader: firmware entry point and terminal wiring.
//!
//! The application is started by the firmware from `\EFI\BOOT\BOOTAA64.EFI`.
//! It initializes the UEFI helpers (allocator, logger, panic handler), clears
//! the screen, shows a 5 second boot menu and then either jumps into the
//! bare-metal kernel (`k`, default) or falls back to the UEFI terminal
//! (`t`, and automatically when the kernel is missing or invalid).

#![no_std]
#![no_main]

extern crate alloc;

mod bootlog;
mod console;
mod emergency;
mod kernel;

use alloc::string::String;
use core::fmt::{self, Write as _};
use core::time::Duration;

use rkos_terminal::commands::DateInfo;
use rkos_terminal::{Key, Session, ShellContext, TextIo};
use uefi::prelude::*;
use uefi::proto::loaded_image::LoadedImage;
use uefi::runtime::{self, ResetType};

use console::UefiTextIo;

/// Fixed-size line buffer for the panic handler (no allocation on panic).
struct PanicBuffer {
    buf: [u8; 512],
    len: usize,
}

impl fmt::Write for PanicBuffer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let space = self.buf.len() - self.len;
        let count = s.len().min(space);
        self.buf[self.len..self.len + count].copy_from_slice(&s.as_bytes()[..count]);
        self.len += count;
        Ok(())
    }
}

/// Last-resort panic handler: print one line on the UEFI console (which the
/// firmware mirrors to the serial port) and halt instead of silently looping.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut message = PanicBuffer {
        buf: [0; 512],
        len: 0,
    };
    let _ = write!(message, "\r\n[PANIC] {}\r\nSystem angehalten.\r\n", info);
    console::emergency_print(&message.buf[..message.len]);
    halt()
}

/// Whether UEFI boot services are still available (they are during the whole
/// bootloader lifetime, but the panic handler must not assume it).
fn boot_services_active() -> bool {
    match uefi::table::system_table_raw() {
        // SAFETY: the system table pointer is live while the application runs.
        Some(table) => unsafe { !table.as_ref().boot_services.is_null() },
        None => false,
    }
}

/// Stop the CPU without busy-spinning.
fn halt() -> ! {
    if console::boot_services_exited() {
        loop {
            // SAFETY: `wfe` only waits for an event.
            unsafe { core::arch::asm!("wfe", options(nomem, nostack)) };
        }
    }
    if boot_services_active() {
        loop {
            uefi::boot::stall(Duration::from_secs(1));
        }
    } else {
        loop {
            core::hint::spin_loop();
        }
    }
}

/// What to start after the boot menu.
enum BootChoice {
    Kernel,
    Terminal,
}

/// Show the boot menu and wait up to five seconds for `k` or `t`.
///
/// The timeout uses the wall clock when available; without a working RTC it
/// falls back to a poll count (each serial poll blocks for the serial timeout).
fn boot_menu(io: &mut UefiTextIo) -> BootChoice {
    io.write(
        b"\r\n  rkos bootloader: Boot-Menue\r\n\
          \x20 System-Paket: \\EFI\\BOOT\\system.rkos\r\n\
          \x20 [k] Kernel starten (Standard, 5 s)\r\n\
          \x20 [t] UEFI-Terminal\r\n\r\n",
    );
    let start = console::wall_clock_ms();
    let serial = io.has_serial();
    let mut polls = 0u32;
    loop {
        match start {
            Some(start_ms) => {
                if let Some(now) = console::wall_clock_ms() {
                    if now < start_ms || now - start_ms >= 5_000 {
                        break;
                    }
                }
            }
            None => {
                let limit = if serial { 5 } else { 2_500 };
                if polls >= limit {
                    break;
                }
            }
        }
        match io.poll_key() {
            Some(Key::Char('t')) | Some(Key::Char('T')) => return BootChoice::Terminal,
            Some(Key::Char('k')) | Some(Key::Char('K')) | Some(Key::Enter) => {
                return BootChoice::Kernel;
            }
            _ => {}
        }
        polls = polls.saturating_add(1);
    }
    BootChoice::Kernel
}

#[entry]
fn main() -> Status {
    // Allocator, logger and panic handler (uefi features).
    uefi::helpers::init().unwrap();

    // Start with a clean screen and a visible cursor.
    uefi::system::with_stdout(|out| {
        let _ = out.clear();
        let _ = out.enable_cursor(true);
    });

    let mut io = UefiTextIo::new();
    let cmdline = load_cmdline();

    if let BootChoice::Kernel = boot_menu(&mut io) {
        match kernel::boot_kernel(&mut io, cmdline.as_bytes()) {
            Ok(()) => unreachable!("kernel handover must not return"),
            Err(err) => {
                io.write(b"\r\n");
                io.write(err.reason.as_bytes());
                io.write(b"\r\n\r\n");
                // Make the same failure large and readable on the monitor; the
                // UEFI console above stays available for the shell.
                emergency::report(err.reason);
            }
        }
    } else {
        io.write(b"UEFI-Terminal gestartet.\r\n\r\n");
    }

    // `boot_ts_ms` is the value of the monotonic millisecond counter at
    // session start, *not* an epoch timestamp (UEFI's time service provides
    // no epoch). `uptime` computes `io.uptime_ms() - boot_ts_ms`.
    let boot_ts_ms = io.uptime_ms();
    let mut ctx = ShellContext::new(boot_ts_ms, cmdline);
    ctx.reboot = Some(uefi_reboot);
    ctx.now = Some(uefi_now);

    // The session owns the terminal loop and only returns on fatal errors.
    Session::new(&mut io, ctx).run()
}

/// `reboot` hook for the shell: cold reset through the UEFI runtime service.
fn uefi_reboot() -> Result<(), rkos_terminal::shell::RebootError> {
    // `runtime::reset` only returns on failure.
    runtime::reset(ResetType::COLD, Status::SUCCESS, None)
}

/// `date` hook for the shell: read the firmware RTC.
///
/// All fields are zero when the RTC is unavailable; the shell renders that as
/// "Zeit nicht verfuegbar".
fn uefi_now() -> DateInfo {
    match runtime::get_time() {
        Ok(t) if t.year() >= 1900 && t.month() != 0 && t.day() != 0 => DateInfo {
            year: t.year(),
            month: t.month(),
            day: t.day(),
            hour: t.hour(),
            minute: t.minute(),
            second: t.second(),
        },
        _ => DateInfo {
            year: 0,
            month: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
        },
    }
}

/// Load options of the image (the "command line" the firmware passed us).
///
/// When booted directly as `BOOTAA64.EFI` this is usually empty.
fn load_cmdline() -> String {
    let image = match uefi::boot::open_protocol_exclusive::<LoadedImage>(uefi::boot::image_handle())
    {
        Ok(image) => image,
        Err(_) => return String::new(),
    };
    match image.load_options_as_cstr16() {
        Ok(options) => String::from(options),
        Err(_) => String::new(),
    }
}
