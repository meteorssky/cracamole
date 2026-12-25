//! One [`Layer`] that formats every event, keeps the last entries for the web page and writes
//! them to stderr.
//!
//! The standalone `guacd` keeps the C guacd format, `guacd[<pid>]: LEVEL:<TAB>message`. The web
//! server writes `<UTC time> <level> <target> [<identity>] <message>`. The identity comes from
//! the spans around the event (`conn`, `sid`, `transfer`), so every layer of one tunnel reports
//! the same one. Control characters are escaped: remote or user supplied text cannot start a new
//! line.

use crate::config::LogLevel;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, SystemTime};
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

pub const MAX_LOG_ENTRIES: usize = 1000;

/// The crates of this repository. Only these may log below warnings.
const WORKSPACE_TARGETS: [&str; 13] = [
    "cracamole_desktop",
    "cracamole_store",
    "cracamole_web",
    "guac_display",
    "guac_protocol",
    "guac_session",
    "guac_terminal",
    "guacd",
    "proto_media",
    "proto_rdp",
    "proto_ssh",
    "proto_telnet",
    "proto_vnc",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
    pub raw: String,
    /// Id of the saved connection the event belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// Short code of the session ([`short_id`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Number of the file transfer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<u64>,
}

static LOG_BUFFER: Mutex<Option<VecDeque<LogEntry>>> = Mutex::new(None);

/// `None` only while panicking: the panic may be reported by the very thread that holds the lock,
/// which must not then wait for itself.
fn lock_buffer() -> Option<MutexGuard<'static, Option<VecDeque<LogEntry>>>> {
    if !std::thread::panicking() {
        return Some(LOG_BUFFER.lock().unwrap_or_else(|p| p.into_inner()));
    }
    for _ in 0..50 {
        match LOG_BUFFER.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    None
}

fn current_time_iso8601() -> String {
    let now = SystemTime::now();
    let since_epoch = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = since_epoch.as_secs();
    let millis = since_epoch.subsec_millis();

    let days = total_secs / 86400;
    let seconds_of_day = total_secs % 86400;
    let hours = seconds_of_day / 3600;
    let minutes = (seconds_of_day % 3600) / 60;
    let seconds = seconds_of_day % 60;

    let mut year = 1970;
    let mut d = days;
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
        let days_in_year = if leap { 366 } else { 365 };
        if d < days_in_year {
            break;
        }
        d -= days_in_year;
        year += 1;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let days_in_months = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 1;
    for &dim in &days_in_months {
        if d < dim {
            break;
        }
        d -= dim;
        month += 1;
    }
    let day = d + 1;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year, month, day, hours, minutes, seconds, millis
    )
}

pub fn append_log(entry: LogEntry) {
    let Some(mut lock) = lock_buffer() else {
        return;
    };
    let buf = lock.get_or_insert_with(|| VecDeque::with_capacity(MAX_LOG_ENTRIES));
    if buf.len() >= MAX_LOG_ENTRIES {
        buf.pop_front();
    }
    buf.push_back(entry);
}

fn level_severity(lvl: &str) -> Option<u8> {
    match lvl.to_ascii_uppercase().as_str() {
        "ERROR" => Some(5),
        "WARN" | "WARNING" => Some(4),
        "INFO" => Some(3),
        "DEBUG" => Some(2),
        "TRACE" => Some(1),
        _ => None,
    }
}

pub fn recent_logs(limit: Option<usize>, min_level: Option<&str>) -> Vec<LogEntry> {
    let Some(lock) = lock_buffer() else {
        return vec![];
    };
    let Some(buf) = lock.as_ref() else {
        return vec![];
    };
    let limit = limit.unwrap_or(200).clamp(1, MAX_LOG_ENTRIES);
    let min_sev = min_level.and_then(level_severity);

    buf.iter()
        .filter(|e| match min_sev {
            Some(sev) => level_severity(&e.level).unwrap_or(0) >= sev,
            None => true,
        })
        .rev()
        .take(limit)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

pub fn clear_logs() {
    if let Some(buf) = lock_buffer().as_mut().and_then(|lock| lock.as_mut()) {
        buf.clear();
    }
}

/// The part of a session id (`$<uuid>`) that is logged.
pub fn short_id(id: &str) -> String {
    id.trim_start_matches('$')
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect()
}

fn unsafe_in_a_line(c: char) -> bool {
    // Line and paragraph separators and the bidirectional overrides are not "control" characters
    // but can still make one entry look like several, or like another one.
    c.is_control() || matches!(c, '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// `text` on one line: control characters become `\n`, `\r`, `\t` or `\u{…}`.
pub fn escape(text: &str) -> Cow<'_, str> {
    if !text.contains(unsafe_in_a_line) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if unsafe_in_a_line(c) => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// What a span says about the events inside it.
#[derive(Debug, Default, Clone)]
struct Identity {
    conn: Option<String>,
    sid: Option<String>,
    transfer: Option<u64>,
}

impl Identity {
    /// Take from an outer span what the inner ones did not say.
    fn inherit(&mut self, outer: &Identity) {
        self.conn = self.conn.take().or_else(|| outer.conn.clone());
        self.sid = self.sid.take().or_else(|| outer.sid.clone());
        self.transfer = self.transfer.or(outer.transfer);
    }

    fn text(&self) -> String {
        let mut parts = Vec::new();
        if let Some(conn) = &self.conn {
            parts.push(format!("conn={conn}"));
        }
        if let Some(sid) = &self.sid {
            parts.push(format!("sid={sid}"));
        }
        if let Some(transfer) = self.transfer {
            parts.push(format!("transfer={transfer}"));
        }
        if parts.is_empty() {
            "-".into()
        } else {
            parts.join(" ")
        }
    }

    fn set(&mut self, name: &str, value: String) {
        let value = escape(&value).into_owned();
        match name {
            "conn" => self.conn = Some(value),
            "sid" => self.sid = Some(value),
            _ => {}
        }
    }
}

impl Visit for Identity {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.set(field.name(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.set(field.name(), format!("{value:?}"));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "transfer" {
            self.transfer = Some(value);
        }
    }
}

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        } else {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            self.0.push_str(&format!("{}={value:?}", field.name()));
        }
    }
}

/// C guacd's level names.
pub fn level_name(l: &Level) -> &'static str {
    match *l {
        Level::ERROR => "ERROR",
        Level::WARN => "WARNING",
        Level::INFO => "INFO",
        Level::DEBUG => "DEBUG",
        Level::TRACE => "TRACE",
    }
}

pub fn format_line(pid: u32, level: &Level, message: &str) -> String {
    format!("guacd[{pid}]: {}:\t{message}", level_name(level))
}

/// Which line format a process writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// The C guacd format.
    Guacd,
    /// Time, level, target, identity and message.
    Web,
}

struct Capture(Format);

impl<S> Layer<S> for Capture
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut identity = Identity::default();
        attrs.record(&mut identity);
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(identity);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            if let Some(identity) = span.extensions_mut().get_mut::<Identity>() {
                values.record(identity);
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut identity = Identity::default();
        for span in ctx.event_scope(event).into_iter().flatten() {
            if let Some(outer) = span.extensions().get::<Identity>() {
                identity.inherit(outer);
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        let message = escape(&message.0).into_owned();
        let metadata = event.metadata();
        let timestamp = current_time_iso8601();
        let level = level_name(metadata.level());
        let raw = match self.0 {
            Format::Guacd => format_line(std::process::id(), metadata.level(), &message),
            Format::Web => format!(
                "{timestamp} {level:<7} {} [{}] {message}",
                metadata.target(),
                identity.text()
            ),
        };
        // A closed stderr must not take the server down.
        let _ = writeln!(std::io::stderr().lock(), "{raw}");
        append_log(LogEntry {
            timestamp,
            level: level.to_string(),
            target: metadata.target().to_string(),
            message,
            raw,
            connection: identity.conn,
            session: identity.sid,
            transfer: identity.transfer,
        });
    }
}

/// `level` for this repository's crates; everything else never goes below warnings, so that
/// turning on debugging cannot make a library print keys or payloads.
pub fn targets(level: LogLevel) -> Targets {
    let level = LevelFilter::from_level(level.tracing_level());
    let others = level.min(LevelFilter::WARN);
    WORKSPACE_TARGETS
        .iter()
        .fold(Targets::new().with_default(others), |targets, name| {
            targets.with_target(*name, level)
        })
}

/// The subscriber [`init`] and [`init_web`] install.
pub fn subscriber(level: LogLevel, format: Format) -> impl Subscriber + Send + Sync {
    tracing_subscriber::registry()
        .with(targets(level))
        .with(Capture(format))
}

/// Log the place of every panic, then do whatever was done before. The payload is left to the
/// previous hook: it can hold data that must not reach the web page's log.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        match info.location() {
            Some(at) => tracing::error!("panic at {}:{}:{}", at.file(), at.line(), at.column()),
            None => tracing::error!("panic at an unknown location"),
        }
        previous(info);
    }));
}

fn install(level: LogLevel, format: Format) {
    if tracing::subscriber::set_global_default(subscriber(level, format)).is_ok() {
        install_panic_hook();
    }
}

/// Install the global subscriber in the C guacd format. Safe to call once; later calls are
/// ignored.
pub fn init(level: LogLevel) {
    install(level, Format::Guacd);
}

/// [`init`] with the web server's format.
pub fn init_web(level: LogLevel) {
    install(level, Format::Web);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_while_the_buffer_is_locked_does_not_deadlock() {
        struct Report;
        impl Drop for Report {
            fn drop(&mut self) {
                append_log(LogEntry::default());
            }
        }
        let held = LOG_BUFFER.lock().unwrap_or_else(|p| p.into_inner());
        let outcome = std::panic::catch_unwind(|| {
            let _report = Report;
            panic!("unit test panic");
        });
        assert!(outcome.is_err());
        drop(held);
    }
}
