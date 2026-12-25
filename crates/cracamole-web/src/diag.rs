//! The browser's `diag` instruction: what its display is doing while frames go unanswered.
//! Written to the server log only, never forwarded to the session.
//!
//! `diag,<kind>,<hidden 0|1>,<a>,<b>`; the meaning of `a` and `b` depends on the kind:
//! `decode-failed`/`decode-timeout` (count on this connection, image bytes), `draw-failed`
//! (count, 0), `stalled`/`recovered` (milliseconds, decodes pending), and `hidden`/`visible`/
//! `frozen`/`resumed` (milliseconds since the previous such change, 0).
//!
//! Uploads report what the server cannot see, for example a proxy's error page:
//! `diag,<kind>,<hidden 0|1>,<stage>,<status>,<source>,<transfer>,<a>,<b>`. `kind` is
//! `upload-failed`, `upload-shrunk` or `upload-exhausted`; `stage` the request (`create`,
//! `chunk`, `status`, `complete`) or `read` for the local file; `status` the HTTP status, 0 for a
//! network failure; `source` `service` (an answer of this server), `other` (anything else, such
//! as something in between) or `none` (no answer); `transfer` the number from the create reply or
//! 0; `a`/`b` are the old and new chunk size when shrunk, otherwise bytes sent and file size.

use std::time::{Duration, Instant};

/// Reports logged per connection and [`WINDOW`]; the rest are only counted.
const LIMIT: u32 = 30;
const WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
struct Report {
    kind: &'static str,
    /// Worth a warning: the picture is (or was) not being drawn.
    warn: bool,
    hidden: bool,
    a: u64,
    b: u64,
}

/// Anything that is not exactly the documented shape is rejected, so nothing the browser sends
/// reaches the log as free text.
fn parse(args: &[String]) -> Option<Report> {
    let [kind, hidden, a, b] = args else {
        return None;
    };
    let (kind, warn) = match kind.as_str() {
        "decode-failed" => ("decode-failed", true),
        "decode-timeout" => ("decode-timeout", true),
        "draw-failed" => ("draw-failed", true),
        "stalled" => ("stalled", true),
        "recovered" => ("recovered", false),
        "hidden" => ("hidden", false),
        "visible" => ("visible", false),
        "frozen" => ("frozen", false),
        "resumed" => ("resumed", false),
        _ => return None,
    };
    let hidden = match hidden.as_str() {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    Some(Report {
        kind,
        warn,
        hidden,
        a: number(a)?,
        b: number(b)?,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct UploadReport {
    kind: &'static str,
    stage: &'static str,
    status: u16,
    source: &'static str,
    transfer: u64,
    a: u64,
    b: u64,
}

impl UploadReport {
    /// Normal refusals of this server (name taken, no permission, too large) are not warnings.
    fn warn(&self) -> bool {
        match self.kind {
            "upload-shrunk" => false,
            "upload-failed" => {
                !(self.source == "service" && matches!(self.status, 403 | 404 | 409 | 413 | 429))
            }
            _ => true,
        }
    }
}

fn number(text: &str) -> Option<u64> {
    text.bytes()
        .all(|c| c.is_ascii_digit())
        .then(|| text.parse::<u64>().ok())
        .flatten()
}

/// The word of the whitelist that `text` is.
fn word(text: &str, allowed: &[&'static str]) -> Option<&'static str> {
    allowed.iter().copied().find(|word| *word == text)
}

fn parse_upload(args: &[String]) -> Option<UploadReport> {
    let [kind, hidden, stage, status, source, transfer, a, b] = args else {
        return None;
    };
    word(hidden, &["0", "1"])?;
    Some(UploadReport {
        kind: word(
            kind,
            &["upload-failed", "upload-shrunk", "upload-exhausted"],
        )?,
        stage: word(stage, &["create", "chunk", "status", "complete", "read"])?,
        status: number(status)
            .and_then(|status| u16::try_from(status).ok())
            .filter(|status| *status <= 599)?,
        source: word(source, &["service", "other", "none"])?,
        transfer: number(transfer)?,
        a: number(a)?,
        b: number(b)?,
    })
}

#[derive(Default)]
struct Limiter {
    window: Option<Instant>,
    logged: u32,
    skipped: u64,
}

/// One connection's reports, rate limited so a misbehaving page cannot flood the log.
pub(crate) struct DiagLog {
    connection: String,
    display: Limiter,
    /// Separate, so that failing uploads cannot hide what the display reports.
    uploads: Limiter,
}

impl DiagLog {
    pub fn new(connection: &str) -> Self {
        Self {
            connection: connection.to_string(),
            display: Limiter::default(),
            uploads: Limiter::default(),
        }
    }

    /// Log a `diag` instruction; a malformed one is ignored.
    pub fn record(&mut self, args: &[String]) {
        let connection = &self.connection;
        if let Some(report) = parse_upload(args) {
            if self.uploads.admit(connection, Instant::now()) {
                log_upload(&report);
            }
            return;
        }
        let Some(report) = parse(args) else {
            return;
        };
        if !self.display.admit(connection, Instant::now()) {
            return;
        }
        let Report {
            kind,
            warn,
            hidden,
            a,
            b,
        } = report;
        if warn {
            tracing::warn!("browser diagnostics: {connection} {kind} hidden={hidden} a={a} b={b}");
        } else {
            tracing::info!("browser diagnostics: {connection} {kind} hidden={hidden} a={a} b={b}");
        }
    }
}

fn log_upload(report: &UploadReport) {
    let UploadReport {
        kind,
        stage,
        status,
        source,
        transfer,
        a,
        b,
    } = *report;
    let numbers = if kind == "upload-shrunk" {
        format!("chunk_bytes={a} next_chunk_bytes={b}")
    } else {
        format!("sent_bytes={a} file_bytes={b}")
    };
    let line = format!(
        "browser upload report: {kind} stage={stage} status={status} source={source} \
         transfer={transfer} {numbers}"
    );
    if report.warn() {
        tracing::warn!("{line}");
    } else {
        tracing::info!("{line}");
    }
}

impl Limiter {
    /// Whether a report arriving at `now` may be logged.
    fn admit(&mut self, connection: &str, now: Instant) -> bool {
        if self
            .window
            .is_none_or(|start| now.duration_since(start) >= WINDOW)
        {
            self.report_skipped(connection);
            self.window = Some(now);
            self.logged = 0;
        }
        if self.logged < LIMIT {
            self.logged += 1;
            true
        } else {
            self.skipped += 1;
            false
        }
    }

    fn report_skipped(&mut self, connection: &str) {
        if self.skipped > 0 {
            tracing::info!(
                "browser diagnostics: {connection} skipped {} reports over the rate limit",
                self.skipped
            );
            self.skipped = 0;
        }
    }
}

impl Drop for DiagLog {
    fn drop(&mut self) {
        self.display.report_skipped(&self.connection);
        self.uploads.report_skipped(&self.connection);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn every_documented_kind_is_accepted_with_its_level() {
        for (kind, warn) in [
            ("decode-failed", true),
            ("decode-timeout", true),
            ("draw-failed", true),
            ("stalled", true),
            ("recovered", false),
            ("hidden", false),
            ("visible", false),
            ("frozen", false),
            ("resumed", false),
        ] {
            let report = parse(&args(&[kind, "1", "12", "0"])).expect(kind);
            assert_eq!((report.kind, report.warn), (kind, warn));
            assert_eq!((report.hidden, report.a, report.b), (true, 12, 0));
        }
    }

    #[test]
    fn malformed_reports_are_rejected() {
        for bad in [
            &[] as &[&str],
            &["stalled", "0", "1"],
            &["stalled", "0", "1", "2", "3"],
            &["other", "0", "1", "2"],
            &["stalled", "2", "1", "2"],
            &["stalled", "true", "1", "2"],
            &["stalled", "0", "-1", "2"],
            &["stalled", "0", "+1", "2"],
            &["stalled", "0", "1.5", "2"],
            &["stalled", "0", "", "2"],
            &["stalled", "0", "1", "x\ny"],
            &["stalled", "0", "99999999999999999999", "2"],
        ] {
            assert_eq!(parse(&args(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn each_minute_logs_thirty_and_counts_the_rest() {
        let mut log = Limiter::default();
        let start = Instant::now();
        let admitted = (0..100).filter(|_| log.admit("c1", start)).count();
        assert_eq!((admitted, log.skipped), (30, 70));
        assert!(!log.admit("c1", start + Duration::from_secs(59)));
        assert!(log.admit("c1", start + Duration::from_secs(60)));
        assert_eq!(log.skipped, 0, "reported when the next window opened");
    }

    #[test]
    fn upload_reports_are_whitelisted_and_leveled() {
        let good = ["upload-failed", "0", "chunk", "413", "other", "3", "0", "9"];
        let report = parse_upload(&args(&good)).unwrap();
        assert_eq!(
            (report.stage, report.status, report.source),
            ("chunk", 413, "other")
        );
        assert!(report.warn(), "a proxy's 413 is a warning");
        for (kind, status, source, warn) in [
            ("upload-failed", "413", "service", false),
            ("upload-failed", "403", "service", false),
            ("upload-failed", "403", "other", true),
            ("upload-failed", "0", "none", true),
            ("upload-failed", "502", "service", true),
            ("upload-shrunk", "413", "other", false),
            ("upload-exhausted", "0", "none", true),
        ] {
            let list = [kind, "1", "chunk", status, source, "0", "1", "2"];
            assert_eq!(parse_upload(&args(&list)).unwrap().warn(), warn, "{list:?}");
        }
        for (index, bad) in [
            (0, "upload-other"),
            (1, "2"),
            (2, "/etc/passwd"),
            (3, "600"),
            (3, "-1"),
            (4, "proxy\nfake line"),
            (5, "x"),
            (6, "1.5"),
            (7, ""),
        ] {
            let mut list = good;
            list[index] = bad;
            assert_eq!(parse_upload(&args(&list)), None, "{list:?}");
        }
        assert_eq!(parse_upload(&args(&good[..7])), None);
        assert_eq!(parse(&args(&good)), None, "not a display report");
    }

    #[test]
    fn upload_reports_have_their_own_limit() {
        let mut log = DiagLog::new("c1");
        let upload = args(&["upload-failed", "0", "chunk", "0", "none", "1", "0", "1"]);
        for _ in 0..100 {
            log.record(&upload);
        }
        assert_eq!((log.uploads.logged, log.uploads.skipped), (LIMIT, 70));
        log.record(&args(&["stalled", "0", "1", "2"]));
        assert_eq!((log.display.logged, log.display.skipped), (1, 0));
    }
}
