//! `rklog` - journalctl/dmesg-style log viewer for `/dev/kmsg`.
//!
//! The kernel side (Vulcan) provides a ring buffer with one record per line:
//!
//! ```text
//! <epoch_ms> <level> <subsystem> <message>
//! 1796318401123 info proc exec /system/start (pid 1)
//! ```
//!
//! * `epoch_ms` - milliseconds since the Unix epoch,
//! * `level` - `debug`, `info`, `warn`, `error` (numeric syslog severities
//!   0..7 are also accepted and folded into the four levels),
//! * `subsystem` - one token without spaces,
//! * `message` - the rest of the line (may contain spaces).
//!
//! The device contract is deliberately small and host-testable:
//! [`Kmsg::read_record`] advances a per-open cursor, [`Kmsg::has_more`] is a
//! non-blocking "data may follow" check (a real `/dev/kmsg` implementation may
//! block in `poll`), [`Kmsg::clear`] empties the ring if the caller is allowed
//! to. The shell only calls `read`/`poll`/`clear`; it never touches kernel
//! internals.
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::clock;
use crate::io::{write_str, TextIo};
use crate::shell::ShellContext;

/// Default rotation threshold for `--save` (1 MiB).
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Log severity, ordered from most to least verbose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }

    /// Parse a level name or a syslog severity `0..7`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Ok(number) = text.parse::<u8>() {
            return Some(match number {
                0..=3 => Level::Error,
                4 => Level::Warn,
                5..=6 => Level::Info,
                _ => Level::Debug,
            });
        }
        Some(match text.to_ascii_lowercase().as_str() {
            "debug" | "dbg" => Level::Debug,
            "info" | "notice" => Level::Info,
            "warn" | "warning" => Level::Warn,
            "error" | "err" | "crit" | "alert" | "emerg" => Level::Error,
            _ => return None,
        })
    }
}

/// One decoded kernel log record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRecord {
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    pub level: Level,
    pub subsystem: String,
    pub message: String,
}

/// Minimal `/dev/kmsg` contract used by [`cmd_rklog`].
pub trait Kmsg: Sync {
    /// Next raw record, or `None` when the current read cursor is at the end.
    fn read_record(&self) -> Option<Vec<u8>>;
    /// Whether more records may arrive (non-blocking poll; may block in a
    /// follow-capable implementation).
    fn has_more(&self) -> bool;
    /// Empty the ring; `false` when the caller is not allowed to.
    fn clear(&self) -> bool;
}

/// Parsed command-line options of `rklog`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Options {
    pub follow: bool,
    pub last: Option<usize>,
    pub since: Option<u32>,
    pub boot: bool,
    pub min_level: Option<Level>,
    pub subsystem: Option<String>,
    pub pattern: Option<String>,
    pub json: bool,
    pub clear: bool,
    pub save: Option<String>,
}

/// Parse a raw record line.
pub fn parse_record(line: &str) -> Option<LogRecord> {
    let line = line.trim_end_matches(['\r', '\n']);
    let mut parts = line.splitn(4, ' ');
    let timestamp = parts.next()?.trim();
    let level = Level::parse(parts.next()?.trim())?;
    let subsystem = parts.next()?.trim();
    if timestamp.is_empty() || subsystem.is_empty() {
        return None;
    }
    let timestamp_ms = timestamp.parse::<u64>().ok()?;
    Some(LogRecord {
        timestamp_ms,
        level,
        subsystem: String::from(subsystem),
        message: String::from(parts.next().unwrap_or("")),
    })
}

/// Parse `HH:MM` into a minute of the day.
pub fn parse_since(text: &str) -> Option<u32> {
    let (hour, minute) = text.split_once(':')?;
    let hour: u32 = hour.trim().parse().ok()?;
    let minute: u32 = minute.trim().parse().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(hour * 60 + minute)
}

fn value_for<'a>(args: &[&'a str], index: &mut usize, flag: &str) -> Result<&'a str, String> {
    *index += 1;
    args.get(*index)
        .copied()
        .ok_or_else(|| format!("Wert fehlt fuer {flag}"))
}

/// Parse the `rklog` argument list (without the command name).
pub fn parse_options(args: &[&str]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index];
        match arg {
            "-f" | "--follow" => options.follow = true,
            "--json" => options.json = true,
            "-c" | "--clear" => options.clear = true,
            "--boot" => options.boot = true,
            "-n" | "--lines" => {
                let value = value_for(args, &mut index, arg)?;
                options.last = Some(
                    value
                        .parse()
                        .map_err(|_| format!("ungueltige Anzahl: {value}"))?,
                );
            }
            "--since" => {
                let value = value_for(args, &mut index, arg)?;
                options.since =
                    Some(parse_since(value).ok_or_else(|| format!("ungueltige Zeit: {value}"))?);
            }
            "-l" | "--level" => {
                let value = value_for(args, &mut index, arg)?;
                options.min_level =
                    Some(Level::parse(value).ok_or_else(|| format!("unbekanntes Level: {value}"))?);
            }
            "-s" | "--subsystem" => {
                let value = value_for(args, &mut index, arg)?;
                options.subsystem = Some(String::from(value));
            }
            "-g" | "--grep" => {
                let value = value_for(args, &mut index, arg)?;
                options.pattern = Some(String::from(value));
            }
            "--save" => {
                let value = value_for(args, &mut index, arg)?;
                options.save = Some(String::from(value));
            }
            other => return Err(format!("unbekannte Option: {other}")),
        }
        index += 1;
    }
    Ok(options)
}

/// One formatted output line (without the CRLF).
pub fn format_plain(record: &LogRecord, utc_offset_minutes: i32) -> String {
    format!(
        "{} {:<5} {:<6} {}",
        clock::format_timestamp_ms(record.timestamp_ms, utc_offset_minutes),
        record.level.as_str(),
        record.subsystem,
        record.message
    )
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}

/// One JSON object (one line) for machine-readable output.
pub fn format_json(record: &LogRecord, utc_offset_minutes: i32) -> String {
    format!(
        "{{\"ts\":{},\"time\":\"{}\",\"level\":\"{}\",\"subsystem\":\"{}\",\"msg\":\"{}\"}}",
        record.timestamp_ms,
        clock::format_timestamp_ms(record.timestamp_ms, utc_offset_minutes),
        record.level.as_str(),
        json_escape(&record.subsystem),
        json_escape(&record.message)
    )
}

/// Whether a record passes the filters (`last`/`boot` are handled by the caller).
pub fn matches(record: &LogRecord, options: &Options) -> bool {
    if let Some(level) = options.min_level {
        if record.level < level {
            return false;
        }
    }
    if let Some(subsystem) = &options.subsystem {
        if !record.subsystem.eq_ignore_ascii_case(subsystem) {
            return false;
        }
    }
    if let Some(pattern) = &options.pattern {
        let haystack = record.message.to_ascii_lowercase();
        if !haystack.contains(&pattern.to_ascii_lowercase()) {
            return false;
        }
    }
    true
}

/// Result of [`append_log`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveInfo {
    /// Bytes appended in this call.
    pub bytes: u64,
    /// Whether the previous file was rotated to `<path>.1`.
    pub rotated: bool,
}

/// Append `data` to `path`; rotate to `<path>.1` when the result would exceed
/// `limit` bytes.
pub fn append_log(
    ctx: &mut ShellContext,
    path: &str,
    data: &[u8],
    limit: u64,
) -> Result<SaveInfo, String> {
    let existing = ctx.fs.read(path).unwrap_or_default();
    let mut rotated = false;
    let mut combined = existing;
    if !combined.is_empty() && combined.len() as u64 + data.len() as u64 > limit {
        let backup = format!("{path}.1");
        if ctx.fs.exists(&backup) {
            ctx.fs
                .remove(&backup)
                .map_err(|error| error.as_str().to_string())?;
        }
        ctx.fs
            .rename(path, &backup)
            .map_err(|error| error.as_str().to_string())?;
        combined = Vec::new();
        rotated = true;
    }
    combined.extend_from_slice(data);
    ctx.fs
        .write(path, &combined)
        .map_err(|error| error.as_str().to_string())?;
    Ok(SaveInfo {
        bytes: data.len() as u64,
        rotated,
    })
}

fn usage(io: &mut dyn TextIo, name: &str) {
    write_str(io, "usage: ");
    write_str(io, name);
    write_str(
        io,
        " [-f] [-n N] [--since HH:MM] [--boot] [-l debug|info|warn|error]\r\n\
         \x20      [-s SUBSYSTEM] [-g PATTERN] [--json] [-c] [--save PATH]\r\n",
    );
}

fn boot_epoch_ms(ctx: &ShellContext) -> u64 {
    let now = (ctx.now_epoch)();
    let uptime = (ctx.uptime_ms)();
    if now == 0 || uptime == 0 {
        return 0;
    }
    now.saturating_mul(1000).saturating_sub(uptime)
}

/// `rklog`, `logs`, `dmesg`: print the kernel ring buffer.
pub fn cmd_rklog(io: &mut dyn TextIo, ctx: &mut ShellContext, args: &[&str]) {
    if args.iter().any(|arg| *arg == "-h" || *arg == "--help") {
        usage(io, "rklog");
        return;
    }
    let options = match parse_options(args) {
        Ok(options) => options,
        Err(message) => {
            write_str(io, "rklog: ");
            write_str(io, &message);
            write_str(io, "\r\n");
            usage(io, "rklog");
            return;
        }
    };
    let Some(device) = ctx.kmsg else {
        write_str(io, "rklog: /dev/kmsg nicht verfuegbar\r\n");
        return;
    };
    if options.clear {
        if device.clear() {
            write_str(io, "rklog: Ring geleert\r\n");
        } else {
            write_str(io, "rklog: Ring leeren nicht erlaubt\r\n");
        }
        return;
    }

    let boot = if options.boot { boot_epoch_ms(ctx) } else { 0 };
    if options.boot && boot == 0 {
        write_str(
            io,
            "rklog: --boot ohne Zeitquelle, zeige alle Eintraege\r\n",
        );
    }

    let mut records: Vec<LogRecord> = Vec::new();
    let mut guard = 0usize;
    loop {
        while let Some(raw) = device.read_record() {
            if let Ok(text) = core::str::from_utf8(&raw) {
                if let Some(record) = parse_record(text) {
                    records.push(record);
                }
            }
        }
        if !options.follow || !device.has_more() {
            break;
        }
        guard += 1;
        if guard > 100_000 {
            break;
        }
    }

    let mut filtered: Vec<LogRecord> = records
        .into_iter()
        .filter(|record| {
            (boot == 0 || record.timestamp_ms >= boot)
                && options
                    .since
                    .map(|since| {
                        clock::minute_of_day(record.timestamp_ms, ctx.utc_offset_minutes) >= since
                    })
                    .unwrap_or(true)
                && matches(record, &options)
        })
        .collect();
    if let Some(last) = options.last {
        if filtered.len() > last {
            filtered.drain(..filtered.len() - last);
        }
    }

    let mut output = String::new();
    for record in &filtered {
        if options.json {
            output.push_str(&format_json(record, ctx.utc_offset_minutes));
        } else {
            output.push_str(&format_plain(record, ctx.utc_offset_minutes));
        }
        output.push_str("\r\n");
    }
    write_str(io, &output);

    if let Some(path) = options.save {
        let path = ctx.fs.resolve(&path, &ctx.cwd);
        let bytes = output.as_bytes();
        match append_log(ctx, &path, bytes, MAX_LOG_BYTES) {
            Ok(info) => {
                write_str(io, "rklog: gespeichert: ");
                write_str(io, &path);
                write_str(io, " (");
                crate::io::write_u64(io, info.bytes);
                write_str(io, " Bytes)");
                if info.rotated {
                    write_str(io, ", vorherige Datei nach .1 rotiert");
                }
                write_str(io, "\r\n");
            }
            Err(message) => {
                write_str(io, "rklog: speichern fehlgeschlagen: ");
                write_str(io, &message);
                write_str(io, "\r\n");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_and_numeric_levels() {
        let record = parse_record("1796318401123 info proc exec /system/start (pid 1)").unwrap();
        assert_eq!(record.timestamp_ms, 1_796_318_401_123);
        assert_eq!(record.level, Level::Info);
        assert_eq!(record.subsystem, "proc");
        assert_eq!(record.message, "exec /system/start (pid 1)");

        let record = parse_record("42 3 fs error opening disk").unwrap();
        assert_eq!(record.level, Level::Error);
        assert_eq!(record.subsystem, "fs");

        let record = parse_record("42 7 kernel debug detail").unwrap();
        assert_eq!(record.level, Level::Debug);
    }

    #[test]
    fn rejects_malformed_records() {
        assert!(parse_record("").is_none());
        assert!(parse_record("not-a-number info proc msg").is_none());
        assert!(parse_record("1 verbose proc msg").is_none());
        assert!(parse_record("1 info").is_none());
    }

    #[test]
    fn options_parse_all_flags() {
        let options = parse_options(&[
            "-f",
            "-n",
            "20",
            "--since",
            "06:30",
            "--boot",
            "-l",
            "warn",
            "-s",
            "proc",
            "-g",
            "exec",
            "--json",
            "--save",
            "/disk/log/boot.log",
        ])
        .unwrap();
        assert!(options.follow);
        assert_eq!(options.last, Some(20));
        assert_eq!(options.since, Some(6 * 60 + 30));
        assert!(options.boot);
        assert_eq!(options.min_level, Some(Level::Warn));
        assert_eq!(options.subsystem.as_deref(), Some("proc"));
        assert_eq!(options.pattern.as_deref(), Some("exec"));
        assert!(options.json);
        assert_eq!(options.save.as_deref(), Some("/disk/log/boot.log"));
    }

    #[test]
    fn options_reject_bad_values() {
        assert!(parse_options(&["-n", "x"]).is_err());
        assert!(parse_options(&["--since", "25:00"]).is_err());
        assert!(parse_options(&["-l", "verbose"]).is_err());
        assert!(parse_options(&["--wat"]).is_err());
        assert!(parse_options(&["-n"]).is_err());
    }

    #[test]
    fn level_order_supports_minimum_filtering() {
        assert!(Level::Debug < Level::Info);
        assert!(Level::Info < Level::Warn);
        assert!(Level::Warn < Level::Error);
    }

    #[test]
    fn plain_format_matches_the_documented_layout() {
        let record = LogRecord {
            timestamp_ms: 1_796_318_401_123,
            level: Level::Info,
            subsystem: String::from("proc"),
            message: String::from("exec /system/start (pid 1)"),
        };
        assert_eq!(
            format_plain(&record, 0),
            "2026-12-03 17:20:01.123 info  proc   exec /system/start (pid 1)"
        );
    }

    #[test]
    fn json_format_escapes_special_characters() {
        let record = LogRecord {
            timestamp_ms: 0,
            level: Level::Warn,
            subsystem: String::from("fs"),
            message: String::from("say \"hi\"\\\n"),
        };
        let json = format_json(&record, 0);
        assert!(json.starts_with("{\"ts\":0,"));
        assert!(json.contains("\\\"hi\\\""));
        assert!(json.contains("\\\\\\n"));
        assert!(json.ends_with('}'));
    }
}
