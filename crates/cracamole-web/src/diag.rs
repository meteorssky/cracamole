//! The browser's `diag` instruction: what its display is doing while frames go unanswered.
//! Written to the server log only, never forwarded to the session.
//!
//! `diag,<kind>,<hidden 0|1>,<a>,<b>`; the meaning of `a` and `b` depends on the kind:
//! `decode-failed`/`decode-timeout` (count on this connection, image bytes), `draw-failed`
//! (count, 0), `stalled`/`recovered` (milliseconds, decodes pending), and `hidden`/`visible`/
//! `frozen`/`resumed` (milliseconds since the previous such change, 0).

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
    let number = |s: &str| {
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    Some(Report {
        kind,
        warn,
        hidden,
        a: number(a)?,
        b: number(b)?,
    })
}

/// One connection's reports, rate limited so a misbehaving page cannot flood the log.
pub(crate) struct DiagLog {
    connection: String,
    window: Option<Instant>,
    logged: u32,
    skipped: u64,
}

impl DiagLog {
    pub fn new(connection: &str) -> Self {
        Self {
            connection: connection.to_string(),
            window: None,
            logged: 0,
            skipped: 0,
        }
    }

    /// Log a `diag` instruction; a malformed one is ignored.
    pub fn record(&mut self, args: &[String]) {
        let Some(report) = parse(args) else {
            return;
        };
        if !self.admit(Instant::now()) {
            return;
        }
        let Report {
            kind,
            warn,
            hidden,
            a,
            b,
        } = report;
        let connection = &self.connection;
        if warn {
            tracing::warn!("browser diagnostics: {connection} {kind} hidden={hidden} a={a} b={b}");
        } else {
            tracing::info!("browser diagnostics: {connection} {kind} hidden={hidden} a={a} b={b}");
        }
    }

    /// Whether a report arriving at `now` may be logged.
    fn admit(&mut self, now: Instant) -> bool {
        if self
            .window
            .is_none_or(|start| now.duration_since(start) >= WINDOW)
        {
            self.report_skipped();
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

    fn report_skipped(&mut self) {
        if self.skipped > 0 {
            tracing::info!(
                "browser diagnostics: {} skipped {} reports over the rate limit",
                self.connection,
                self.skipped
            );
            self.skipped = 0;
        }
    }
}

impl Drop for DiagLog {
    fn drop(&mut self) {
        self.report_skipped();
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
        let mut log = DiagLog::new("c1");
        let start = Instant::now();
        let admitted = (0..100).filter(|_| log.admit(start)).count();
        assert_eq!((admitted, log.skipped), (30, 70));
        assert!(!log.admit(start + Duration::from_secs(59)));
        assert!(log.admit(start + Duration::from_secs(60)));
        assert_eq!(log.skipped, 0, "reported when the next window opened");
    }
}
