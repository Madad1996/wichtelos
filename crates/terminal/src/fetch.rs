//! `fetch`: a fastfetch/neofetch-style system summary shown on successful boot.
//!
//! Pure ASCII (the UEFI console does not interpret ANSI colours and the browser
//! terminal shows them literally), no allocation-heavy formatting, and safe to
//! call at any time. Platforms fill [`SysInfo`] with the facts they know; the
//! rest (uptime, RAMFS usage, date) is derived from the [`ShellContext`].
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use crate::commands::DateInfo;
use crate::io::{write_str, TextIo};
use crate::shell::ShellContext;

/// System facts supplied by the platform (bootloader or kernel).
#[derive(Clone, Copy)]
pub struct SysInfo {
    /// OS name and version, e.g. `rkos 0.2.0`.
    pub os: &'static str,
    /// Kernel/loader description, e.g. `0.2.0 (bare metal, MMU)`.
    pub kernel: &'static str,
    /// Architecture string, e.g. `aarch64 (ARMv8-A)`.
    pub arch: &'static str,
    /// CPU description, e.g. `cortex-a57 (QEMU virt)`.
    pub cpu: &'static str,
    /// Current exception level (0..=3).
    pub el: u8,
    /// Total kernel heap in KiB (0 = unknown / not applicable).
    pub heap_total_kib: u32,
    /// Free kernel heap in KiB (0 = unknown / not applicable).
    pub heap_free_kib: u32,
    /// Console backend, e.g. `PL011 UART` or `UEFI console`.
    pub terminal: &'static str,
    /// Extra one-line feature summary, e.g. `4-level MMU, 48-bit VA`.
    pub features: &'static str,
    /// Detected RAM in MiB (0 = unknown).
    pub ram_mib: u32,
    /// Fallback uptime in ms when the backend has no counter.
    pub uptime_ms: u64,
}

impl SysInfo {
    pub const fn new() -> Self {
        Self {
            os: "rkos",
            kernel: "unknown",
            arch: "aarch64 (ARMv8-A)",
            cpu: "unknown",
            el: 1,
            heap_total_kib: 0,
            heap_free_kib: 0,
            terminal: "unknown",
            features: "-",
            ram_mib: 0,
            uptime_ms: 0,
        }
    }
}

impl Default for SysInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// Left-hand logo, five rows of block letters spelling `RKOS`.
const LOGO: [&str; 5] = [
    "  ####   #   #   ####   #### ",
    "  #   #  #  #   #   #  #     ",
    "  ####   ###    #   #   ###  ",
    "  # #    #  #   #   #      # ",
    "  #  #   #   #  ####   ####  ",
];

fn uptime_ms(io: &dyn TextIo, ctx: &ShellContext) -> u64 {
    let now = io.uptime_ms();
    if now == 0 {
        // Backends without a counter: the context value is the best we have.
        ctx.boot_ts_ms.max(ctx.sysinfo.uptime_ms)
    } else {
        now.saturating_sub(ctx.boot_ts_ms)
    }
}

fn fmt_uptime(ms: u64) -> String {
    let secs = ms / 1000;
    let millis = ms % 1000;
    if secs < 60 {
        let mut s = String::new();
        let _ = write!(s, "{}.{:03} s", secs, millis);
        s
    } else {
        let mut s = String::new();
        let _ = write!(s, "{}m {:02}s", secs / 60, secs % 60);
        s
    }
}

fn fmt_date(d: &DateInfo) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        d.year, d.month, d.day, d.hour, d.minute, d.second
    );
    s
}

/// Build the label/value rows shown to the right of the logo.
fn info_rows(io: &dyn TextIo, ctx: &ShellContext) -> Vec<(&'static str, String)> {
    let si = &ctx.sysinfo;
    let mut rows: Vec<(&'static str, String)> = Vec::new();

    let mut os = String::from(si.os);
    if ctx.version != si.os {
        os.push(' ');
        os.push_str(ctx.version);
    }
    rows.push(("OS", os));
    rows.push(("Kernel", String::from(si.kernel)));
    rows.push(("Arch", String::from(si.arch)));
    rows.push(("CPU", String::from(si.cpu)));
    rows.push(("EL", alloc::format!("EL{}", si.el)));
    if si.ram_mib > 0 {
        rows.push(("RAM", alloc::format!("{} MiB", si.ram_mib)));
    }
    rows.push(("Features", String::from(si.features)));

    if si.heap_total_kib > 0 {
        rows.push((
            "Heap",
            alloc::format!(
                "{} KiB total / {} KiB free",
                si.heap_total_kib,
                si.heap_free_kib
            ),
        ));
    }

    rows.push(("Uptime", fmt_uptime(uptime_ms(io, ctx))));
    rows.push(("Terminal", String::from(si.terminal)));

    let fs = &ctx.fs;
    rows.push((
        "FS",
        alloc::format!(
            "RAMFS {} Dateien / Verzeichnisse, {} B belegt",
            fs.entries(),
            fs.used_bytes()
        ),
    ));

    if let Some(now) = ctx.now {
        rows.push(("Date", fmt_date(&now())));
    }

    rows
}

/// Render the boot summary. `io` is used for the uptime fallback only.
pub fn render(io: &mut dyn TextIo, ctx: &ShellContext) {
    let rows = info_rows(io, ctx);
    let logo_w = LOGO.iter().map(|l| l.len()).max().unwrap_or(0);

    write_str(io, "\r\n");
    let mut i = 0;
    let rows_len = rows.len();
    let logo_len = LOGO.len();
    while i < rows_len || i < logo_len {
        if i < logo_len {
            write_str(io, LOGO[i]);
            // pad the logo column
            for _ in LOGO[i].len()..logo_w + 4 {
                io.write(b" ");
            }
        } else {
            for _ in 0..logo_w + 4 {
                io.write(b" ");
            }
        }
        if i < rows_len {
            let (label, value) = &rows[i];
            write_str(io, label);
            for _ in label.len()..10 {
                io.write(b" ");
            }
            write_str(io, ": ");
            write_str(io, value);
        }
        io.write(b"\r\n");
        i += 1;
    }
    write_str(io, "\r\n");
    write_str(io, "  Tipp: 'help' zeigt alle Kommandos.\r\n");
    write_str(io, "\r\n");
}

/// Render only the compact one-line banner (used after `clear`, for example).
pub fn short_banner(io: &mut dyn TextIo, ctx: &ShellContext) {
    write_str(io, "rkos ");
    write_str(io, ctx.sysinfo.os);
    write_str(io, " - ");
    write_str(io, ctx.sysinfo.arch);
    write_str(io, "\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ramfs::RamFs;
    use crate::shell::ShellContext;
    use alloc::vec::Vec;

    struct MockIo {
        out: Vec<u8>,
        uptime: u64,
    }
    impl MockIo {
        fn new(uptime: u64) -> Self {
            Self {
                out: Vec::new(),
                uptime,
            }
        }
        fn text(&self) -> &str {
            core::str::from_utf8(&self.out).unwrap()
        }
    }
    impl TextIo for MockIo {
        fn write(&mut self, bytes: &[u8]) {
            self.out.extend_from_slice(bytes);
        }
        fn poll_key(&mut self) -> Option<crate::io::Key> {
            None
        }
        fn uptime_ms(&self) -> u64 {
            self.uptime
        }
    }

    fn context() -> ShellContext {
        let mut ctx = ShellContext::new(0, String::new());
        ctx.version = "0.2.0 (kernel)";
        ctx.sysinfo = SysInfo {
            os: "rkos 0.2.0",
            kernel: "0.2.0 (bare metal, MMU)",
            arch: "aarch64 (ARMv8-A)",
            cpu: "cortex-a57 (QEMU virt)",
            el: 1,
            heap_total_kib: 8192,
            heap_free_kib: 8000,
            terminal: "PL011 UART",
            features: "4-level MMU, 48-bit VA",
            ram_mib: 4096,
            uptime_ms: 0,
        };
        ctx
    }

    #[test]
    fn renders_logo_and_all_labels() {
        let mut io = MockIo::new(1234);
        let ctx = context();
        render(&mut io, &ctx);
        let t = io.text();
        assert!(t.contains("####"), "logo missing:\n{t}");
        for label in [
            "OS", "Kernel", "Arch", "CPU", "EL", "Features", "Heap", "Uptime", "Terminal", "FS",
        ] {
            assert!(t.contains(label), "label {label} missing:\n{t}");
        }
        assert!(t.contains("cortex-a57"), "{t}");
        assert!(t.contains("1.234 s"), "uptime formatting:\n{t}");
        assert!(t.contains("8192 KiB total / 8000 KiB free"), "{t}");
        assert!(t.contains("RAMFS"), "{t}");
        assert!(t.contains("help"), "{t}");
    }

    #[test]
    fn uptime_uses_relative_counter() {
        let mut io = MockIo::new(65000);
        let mut ctx = context();
        ctx.boot_ts_ms = 5000;
        render(&mut io, &ctx);
        assert!(io.text().contains("1m 00s"), "{}", io.text());
    }

    #[test]
    fn heap_row_hidden_when_unknown() {
        let mut io = MockIo::new(0);
        let mut ctx = context();
        ctx.sysinfo.heap_total_kib = 0;
        render(&mut io, &ctx);
        assert!(!io.text().contains("Heap"), "{}", io.text());
    }

    #[test]
    fn every_line_is_pure_ascii_and_crlf() {
        let mut io = MockIo::new(999);
        let ctx = context();
        render(&mut io, &ctx);
        let t = io.text();
        assert!(t.is_ascii(), "non-ascii output");
        assert!(t.contains("\r\n"));
        // every '\n' is preceded by '\r'
        for (i, b) in t.bytes().enumerate() {
            if b == b'\n' {
                assert!(i > 0 && t.as_bytes()[i - 1] == b'\r');
            }
        }
        let _ = RamFs::new();
    }
}
