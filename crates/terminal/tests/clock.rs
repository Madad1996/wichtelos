//! Integration tests for the clock commands `date`, `uptime` and `tz`.
//!
//! The formatting itself is unit-tested in `src/clock.rs`; these tests drive the
//! commands through the shell context and check the exact command output, the
//! session-only time-zone override and the no-RTC fallback.

use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::shell::{Shell, ShellContext};

/// 2026-12-03 19:15:42 UTC (a Thursday).
const THURSDAY_EVENING_UTC: u64 = 1_796_325_342;
/// 2026-12-03 00:00:00 UTC.
const THURSDAY_MIDNIGHT_UTC: u64 = 1_796_256_000;
/// 2026-12-03 01:30:00 UTC.
const THURSDAY_EARLY_UTC: u64 = 1_796_261_400;

#[derive(Default)]
struct MockIo {
    out: Vec<u8>,
    uptime: u64,
}

impl TextIo for MockIo {
    fn write(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn poll_key(&mut self) -> Option<Key> {
        None
    }

    fn uptime_ms(&self) -> u64 {
        self.uptime
    }
}

impl MockIo {
    fn text(&self) -> String {
        assert!(self.out.is_ascii(), "output must be ASCII: {:?}", self.out);
        String::from_utf8(self.out.clone()).expect("ASCII is valid UTF-8")
    }
}

fn shell() -> Shell {
    let mut shell = Shell::new(ShellContext::new(0, String::new()));
    shell.init();
    shell
}

fn run_text(shell: &mut Shell, line: &str) -> String {
    let mut io = MockIo::default();
    shell.execute_line(&mut io, line);
    io.text()
}

// ---------------------------------------------------------------------------
// date
// ---------------------------------------------------------------------------

#[test]
fn date_formats_24h_with_cet() {
    let mut shell = shell();
    shell.ctx.now_epoch = || THURSDAY_EVENING_UTC;
    shell.ctx.utc_offset_minutes = 60;
    assert_eq!(
        run_text(&mut shell, "date"),
        "Do 3. Dez 2026, 20:15:42 CET (UTC+01:00)\r\n"
    );
}

#[test]
fn date_formats_12h_with_am_pm() {
    let mut shell = shell();
    shell.ctx.now_epoch = || THURSDAY_EVENING_UTC;
    shell.ctx.utc_offset_minutes = 60;
    shell.ctx.clock_24h = false;
    assert_eq!(
        run_text(&mut shell, "date"),
        "Do 3. Dez 2026, 8:15:42 PM CET (UTC+01:00)\r\n"
    );
}

#[test]
fn date_handles_midnight() {
    let mut shell = shell();
    shell.ctx.now_epoch = || THURSDAY_MIDNIGHT_UTC;
    assert_eq!(
        run_text(&mut shell, "date"),
        "Do 3. Dez 2026, 00:00:00 UTC (UTC+00:00)\r\n"
    );
}

#[test]
fn date_handles_a_negative_offset_across_midnight() {
    let mut shell = shell();
    shell.ctx.now_epoch = || THURSDAY_EARLY_UTC;
    shell.ctx.utc_offset_minutes = -5 * 60;
    assert_eq!(
        run_text(&mut shell, "date"),
        "Mi 2. Dez 2026, 20:30:00 (UTC-05:00)\r\n"
    );
}

#[test]
fn date_uses_the_configured_timezone_label() {
    let mut shell = shell();
    shell.ctx.now_epoch = || THURSDAY_EVENING_UTC;
    shell.ctx.utc_offset_minutes = 60;
    shell.ctx.tz_label = "MEZ";
    assert_eq!(
        run_text(&mut shell, "date"),
        "Do 3. Dez 2026, 20:15:42 MEZ (UTC+01:00)\r\n"
    );
}

#[test]
fn date_without_rtc_reports_uptime() {
    let mut shell = shell();
    shell.ctx.uptime_ms = || 312_000;
    assert_eq!(
        run_text(&mut shell, "date"),
        "keine RTC, Uptime 00:05:12\r\n"
    );
}

// ---------------------------------------------------------------------------
// uptime
// ---------------------------------------------------------------------------

#[test]
fn uptime_uses_the_platform_clock() {
    let mut shell = shell();
    shell.ctx.uptime_ms = || 312_000;
    assert_eq!(run_text(&mut shell, "uptime"), "up 5m 12s\r\n");

    shell.ctx.uptime_ms = || 3_723_000;
    assert_eq!(run_text(&mut shell, "uptime"), "up 1h 2m 3s\r\n");
}

#[test]
fn uptime_falls_back_to_the_terminal_counter() {
    let mut shell = shell();
    let mut io = MockIo {
        uptime: 90_000,
        out: Vec::new(),
    };
    shell.execute_line(&mut io, "uptime");
    assert_eq!(io.text(), "up 1m 30s\r\n");
}

// ---------------------------------------------------------------------------
// tz
// ---------------------------------------------------------------------------

#[test]
fn tz_without_argument_shows_offset_label_and_format() {
    let mut shell = shell();
    shell.ctx.utc_offset_minutes = 60;
    assert_eq!(
        run_text(&mut shell, "tz"),
        "Zeitzone: CET (UTC+01:00), 24h\r\n"
    );

    shell.ctx.clock_24h = false;
    assert_eq!(
        run_text(&mut shell, "tz"),
        "Zeitzone: CET (UTC+01:00), 12h\r\n"
    );
}

#[test]
fn tz_sets_the_offset_for_the_session_only() {
    let mut shell = shell();
    shell.ctx.utc_offset_minutes = 60;
    shell.ctx.tz_label = "CET";

    let out = run_text(&mut shell, "tz +02:00");
    assert_eq!(
        out,
        "Zeitzone gesetzt: CEST (UTC+02:00) (nur diese Sitzung)\r\n\
         dauerhaft: Einstellungen-App oder /disk/rkos/settings.conf\r\n"
    );
    assert_eq!(shell.ctx.utc_offset_minutes, 120);
    assert_eq!(shell.ctx.tz_label, "");

    shell.ctx.now_epoch = || THURSDAY_EVENING_UTC;
    assert_eq!(
        run_text(&mut shell, "date"),
        "Do 3. Dez 2026, 21:15:42 CEST (UTC+02:00)\r\n"
    );
}

#[test]
fn tz_accepts_negative_offsets_without_a_label() {
    let mut shell = shell();
    assert_eq!(
        run_text(&mut shell, "tz -05:30"),
        "Zeitzone gesetzt: (UTC-05:30) (nur diese Sitzung)\r\n\
         dauerhaft: Einstellungen-App oder /disk/rkos/settings.conf\r\n"
    );
    assert_eq!(shell.ctx.utc_offset_minutes, -330);
    assert_eq!(run_text(&mut shell, "tz"), "Zeitzone: (UTC-05:30), 24h\r\n");
}

#[test]
fn tz_accepts_utc_and_compact_offsets() {
    let mut shell = shell();
    run_text(&mut shell, "tz +2");
    assert_eq!(shell.ctx.utc_offset_minutes, 120);
    run_text(&mut shell, "tz UTC");
    assert_eq!(shell.ctx.utc_offset_minutes, 0);
    assert_eq!(
        run_text(&mut shell, "tz"),
        "Zeitzone: UTC (UTC+00:00), 24h\r\n"
    );
}

#[test]
fn tz_rejects_invalid_offsets() {
    let mut shell = shell();
    shell.ctx.utc_offset_minutes = 60;
    assert_eq!(
        run_text(&mut shell, "tz +99:00"),
        "tz: ungueltiger Offset: +99:00\r\nusage: tz [+-HH:MM]\r\n"
    );
    assert_eq!(shell.ctx.utc_offset_minutes, 60);

    assert_eq!(
        run_text(&mut shell, "tz +1 +2"),
        "tz: zu viele Argumente\r\nusage: tz [+-HH:MM]\r\n"
    );
}

#[test]
fn clock_output_is_ascii_and_crlf() {
    let mut shell = shell();
    shell.ctx.now_epoch = || THURSDAY_EVENING_UTC;
    shell.ctx.utc_offset_minutes = 120;
    for line in ["date", "uptime", "tz", "help tz"] {
        let io = run_text(&mut shell, line);
        assert!(io.is_ascii(), "{line} produced non-ASCII: {io:?}");
        for (index, byte) in io.as_bytes().iter().enumerate() {
            if *byte == b'\n' {
                assert!(
                    index > 0 && io.as_bytes()[index - 1] == b'\r',
                    "{line} has a bare LF at {index}"
                );
            }
        }
    }
}
