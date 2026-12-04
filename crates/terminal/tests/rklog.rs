//! Host tests for `rklog` (`/dev/kmsg` viewer, aliases `logs`/`dmesg`).
use std::collections::VecDeque;
use std::sync::Mutex;

use rkos_terminal::io::{Key, TextIo};
use rkos_terminal::log::{self, Kmsg, Level};
use rkos_terminal::shell::{Shell, ShellContext};

struct MockKmsg {
    records: Mutex<VecDeque<Vec<u8>>>,
    clear_allowed: bool,
    cleared: Mutex<bool>,
}

impl MockKmsg {
    fn leak(lines: &[&str]) -> &'static MockKmsg {
        Self::leak_with(lines, true)
    }

    fn leak_with(lines: &[&str], clear_allowed: bool) -> &'static MockKmsg {
        Box::leak(Box::new(MockKmsg {
            records: Mutex::new(lines.iter().map(|line| line.as_bytes().to_vec()).collect()),
            clear_allowed,
            cleared: Mutex::new(false),
        }))
    }
}

impl Kmsg for MockKmsg {
    fn read_record(&self) -> Option<Vec<u8>> {
        self.records.lock().unwrap().pop_front()
    }

    fn has_more(&self) -> bool {
        !self.records.lock().unwrap().is_empty()
    }

    fn clear(&self) -> bool {
        *self.cleared.lock().unwrap() = true;
        self.records.lock().unwrap().clear();
        self.clear_allowed
    }
}

struct MockIo {
    out: Vec<u8>,
}

impl TextIo for MockIo {
    fn write(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn poll_key(&mut self) -> Option<Key> {
        None
    }
}

fn shell_with(device: Option<&'static MockKmsg>) -> Shell {
    let mut ctx = ShellContext::new(0, String::new());
    ctx.kmsg = device.map(|device| device as &'static dyn Kmsg);
    let mut shell = Shell::new(ctx);
    shell.init();
    shell
}

fn run(shell: &mut Shell, line: &str) -> String {
    let mut io = MockIo { out: Vec::new() };
    shell.execute_line(&mut io, line);
    String::from_utf8_lossy(&io.out).into_owned()
}

fn record(ts: u64, level: &str, subsystem: &str, message: &str) -> String {
    format!("{ts} {level} {subsystem} {message}")
}

#[test]
fn prints_formatted_records() {
    let device = MockKmsg::leak(&[
        "1796318401123 info proc exec /system/start (pid 1)",
        "1796318402123 warn fs disk full",
    ]);
    let mut shell = shell_with(Some(device));
    let out = run(&mut shell, "rklog");
    assert!(
        out.contains("2026-12-03 17:20:01.123 info  proc   exec /system/start (pid 1)"),
        "{out:?}"
    );
    assert!(out.contains("warn  fs     disk full"), "{out:?}");
    assert_eq!(out.matches("\r\n").count(), 2, "one CRLF per record");
}

#[test]
fn filters_by_level_subsystem_pattern_and_count() {
    let records = [
        "100 info proc start",
        "200 warn fs disk full",
        "300 error net link down",
    ];

    // Each run consumes the records (cursor semantics), so use a fresh mock.
    let out = run(
        &mut shell_with(Some(MockKmsg::leak(&records))),
        "rklog -l warn",
    );
    assert!(!out.contains("start"), "{out:?}");
    assert!(out.contains("disk full") && out.contains("link down"));

    let out = run(
        &mut shell_with(Some(MockKmsg::leak(&records))),
        "rklog -s fs",
    );
    assert!(out.contains("disk full") && !out.contains("link down"));

    let out = run(
        &mut shell_with(Some(MockKmsg::leak(&records))),
        "rklog -g LINK",
    );
    assert!(out.contains("link down") && !out.contains("disk full"));

    let out = run(
        &mut shell_with(Some(MockKmsg::leak(&records))),
        "rklog -n 1",
    );
    assert!(out.contains("link down") && !out.contains("disk full"));

    let out = run(
        &mut shell_with(Some(MockKmsg::leak(&records))),
        "rklog -l error -s net -g link",
    );
    assert!(out.contains("link down"));
}

#[test]
fn since_filters_by_local_time_of_day() {
    // 06:30 and 20:15 UTC.
    let device = MockKmsg::leak(&[
        "1796279400000 info proc early",
        "1796328900000 info proc late",
    ]);
    let mut shell = shell_with(Some(device));
    let out = run(&mut shell, "rklog --since 12:00");
    assert!(!out.contains("early"), "{out:?}");
    assert!(out.contains("late"), "{out:?}");
}

#[test]
fn boot_filter_uses_now_and_uptime() {
    // now = 17:20:10, uptime 40 s -> boot at 17:19:30.
    let device = MockKmsg::leak(&[
        "1796318360000 info proc before_boot",
        "1796318400000 info proc after_boot",
    ]);
    let mut shell = shell_with(Some(device));
    shell.ctx.now_epoch = || 1_796_318_410; // 17:20:10 UTC
    shell.ctx.uptime_ms = || 40_000;
    let out = run(&mut shell, "rklog --boot");
    assert!(!out.contains("before_boot"), "{out:?}");
    assert!(out.contains("after_boot"), "{out:?}");
}

#[test]
fn json_output_is_machine_readable() {
    let device = MockKmsg::leak(&["100 warn fs say \"hi\""]);
    let mut shell = shell_with(Some(device));
    let out = run(&mut shell, "rklog --json");
    assert!(out.starts_with("{\"ts\":100,"), "{out:?}");
    assert!(out.contains("\"level\":\"warn\""), "{out:?}");
    assert!(out.contains("\"subsystem\":\"fs\""), "{out:?}");
    assert!(out.contains("say \\\"hi\\\""), "{out:?}");
    assert!(out.ends_with("}\r\n"), "{out:?}");
}

#[test]
fn follow_prints_until_the_device_is_empty() {
    let device = MockKmsg::leak(&["1 info a one", "2 info a two", "3 info a three"]);
    let mut shell = shell_with(Some(device));
    let out = run(&mut shell, "rklog -f");
    assert!(out.contains("one") && out.contains("two") && out.contains("three"));
}

#[test]
fn clear_reports_permission_errors() {
    let allowed = MockKmsg::leak(&["1 info a x"]);
    let mut shell = shell_with(Some(allowed));
    assert_eq!(run(&mut shell, "rklog -c"), "rklog: Ring geleert\r\n");

    let denied = MockKmsg::leak_with(&["1 info a x"], false);
    let mut shell = shell_with(Some(denied));
    assert_eq!(
        run(&mut shell, "rklog -c"),
        "rklog: Ring leeren nicht erlaubt\r\n"
    );
}

#[test]
fn aliases_are_registered_and_work() {
    let device = MockKmsg::leak(&["1 info a via_alias"]);
    let mut shell = shell_with(Some(device));
    for command in ["logs", "dmesg", "rklog"] {
        let device = MockKmsg::leak(&["1 info a via_alias"]);
        shell.ctx.kmsg = Some(device as &'static dyn Kmsg);
        assert!(
            run(&mut shell, command).contains("via_alias"),
            "{command} alias failed"
        );
    }
    assert!(run(&mut shell, "help rklog").contains("rklog:"));
}

#[test]
fn missing_device_and_bad_options_are_reported() {
    let mut shell = shell_with(None);
    assert_eq!(
        run(&mut shell, "rklog"),
        "rklog: /dev/kmsg nicht verfuegbar\r\n"
    );

    let device = MockKmsg::leak(&[]);
    let mut shell = shell_with(Some(device));
    assert!(run(&mut shell, "rklog -l loud").starts_with("rklog: unbekanntes Level"));
    assert!(run(&mut shell, "rklog --since 99:99").contains("ungueltige Zeit"));
    assert!(run(&mut shell, "rklog -n viele").contains("ungueltige Anzahl"));
}

#[test]
fn save_appends_to_the_target_file() {
    let device = MockKmsg::leak(&["1 info proc first"]);
    let mut shell = shell_with(Some(device));
    let _ = shell.ctx.fs.mkdir("/disk");
    let _ = shell.ctx.fs.mkdir("/disk/log");
    let out = run(&mut shell, "rklog --save /disk/log/boot.log");
    assert!(out.contains("first"), "{out:?}");
    assert!(
        out.contains("rklog: gespeichert: /disk/log/boot.log ("),
        "{out:?}"
    );
    let first = shell.ctx.fs.read("/disk/log/boot.log").unwrap().to_vec();
    shell.ctx.kmsg = Some(MockKmsg::leak(&["2 info proc second"]) as &'static dyn Kmsg);
    assert!(run(&mut shell, "rklog --save /disk/log/boot.log").contains("gespeichert"));
    let second = shell.ctx.fs.read("/disk/log/boot.log").unwrap().to_vec();
    assert!(second.len() > first.len(), "append did not grow the file");
    assert!(String::from_utf8_lossy(&second).contains("second"));
}

#[test]
fn append_log_rotates_at_the_limit() {
    let mut ctx = ShellContext::new(0, String::new());
    let _ = ctx.fs.mkdir("/disk");
    let _ = ctx.fs.mkdir("/disk/log");
    let path = "/disk/log/boot.log";
    ctx.fs.write(path, &[b'a'; 60]).unwrap();
    let info = log::append_log(&mut ctx, path, &[b'b'; 60], 100).unwrap();
    assert!(info.rotated);
    assert_eq!(ctx.fs.read(path).unwrap(), &[b'b'; 60]);
    assert_eq!(ctx.fs.read("/disk/log/boot.log.1").unwrap(), &[b'a'; 60]);

    // A second append below the limit does not rotate again.
    let info = log::append_log(&mut ctx, path, &[b'c'; 10], 100).unwrap();
    assert!(!info.rotated);
    assert_eq!(ctx.fs.read(path).unwrap().len(), 70);
}

#[test]
fn levels_parse_and_order() {
    assert_eq!(Level::parse("warn"), Some(Level::Warn));
    assert_eq!(Level::parse("ERROR"), Some(Level::Error));
    assert_eq!(Level::parse("7"), Some(Level::Debug));
    assert_eq!(Level::parse("0"), Some(Level::Error));
    assert_eq!(Level::parse("verbose"), None);
}
