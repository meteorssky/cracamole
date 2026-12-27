//! 日誌格式、跳脫、識別與等級範圍。用執行緒區域的 subscriber，不安裝全域的。

use guacd::config::LogLevel;
use guacd::logging::{recent_logs, short_id, subscriber, Format, LogEntry};
use tracing::subscriber::with_default;

fn entries(marker: &str) -> Vec<LogEntry> {
    recent_logs(Some(1000), None)
        .into_iter()
        .filter(|entry| entry.message.contains(marker))
        .collect()
}

#[test]
fn a_web_line_has_utc_time_level_target_identity_and_message() {
    with_default(subscriber(LogLevel::Info, Format::Web), || {
        let tunnel =
            tracing::error_span!("tunnel", conn = "c-1", sid = tracing::field::Empty).entered();
        tracing::info!(target: "guacd::test", "format-case before");
        tunnel.record("sid", short_id("$1a2b3c4d-0000-4000-8000-000000000000"));
        let _transfer = tracing::error_span!("transfer", transfer = 7u64).entered();
        tracing::warn!(target: "proto_ssh::sftp", "format-case after");
    });
    let lines = entries("format-case");
    assert_eq!(lines.len(), 2);
    let [before, after] = &lines[..] else {
        unreachable!()
    };
    // 2026-01-02T03:04:05.678Z
    let time = &before.timestamp;
    assert_eq!(
        (time.len(), &time[10..11], &time[19..20], &time[23..]),
        (24, "T", ".", "Z")
    );
    assert_eq!(
        before.raw,
        format!("{time} INFO    guacd::test [conn=c-1] format-case before")
    );
    assert_eq!(
        after.raw,
        format!(
            "{} WARNING proto_ssh::sftp [conn=c-1 sid=1a2b3c4d transfer=7] format-case after",
            after.timestamp
        )
    );
    assert_eq!(after.connection.as_deref(), Some("c-1"));
    assert_eq!(after.session.as_deref(), Some("1a2b3c4d"));
    assert_eq!(after.transfer, Some(7));
}

#[test]
fn an_event_outside_any_span_has_an_empty_identity() {
    with_default(subscriber(LogLevel::Info, Format::Web), || {
        tracing::info!(target: "guacd::test", "no-identity-case [conn=forged]");
    });
    let line = &entries("no-identity-case")[0];
    assert!(
        line.raw.contains(" guacd::test [-] no-identity-case"),
        "{}",
        line.raw
    );
    assert_eq!(line.connection, None);
}

#[test]
fn control_characters_cannot_start_another_line() {
    let hostile = "a\r\nFAKE ERROR\tb\u{1b}[2J\u{2028}c\u{202e}d\u{0}";
    for format in [Format::Web, Format::Guacd] {
        with_default(subscriber(LogLevel::Info, format), || {
            let _span = tracing::error_span!("tunnel", conn = hostile).entered();
            tracing::info!(target: "guacd::test", name = %hostile, "escape-case {hostile}");
        });
    }
    let lines = entries("escape-case");
    assert_eq!(lines.len(), 2);
    for line in lines {
        for text in [&line.raw, &line.message, line.connection.as_ref().unwrap()] {
            // The C format has one tab of its own, after the level.
            let text = text.replacen(":\t", ": ", 1);
            assert!(
                !text
                    .chars()
                    .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{202e}'),
                "{text:?}"
            );
        }
        assert!(
            line.message
                .contains(r"a\r\nFAKE ERROR\tb\u{1b}[2J\u{2028}c\u{202e}d\u{0}"),
            "{}",
            line.message
        );
    }
}

#[test]
fn the_guacd_format_has_no_time_or_identity() {
    with_default(subscriber(LogLevel::Info, Format::Guacd), || {
        let _span = tracing::error_span!("tunnel", conn = "c-9").entered();
        tracing::warn!(target: "guacd::test", "guacd-line-case");
    });
    assert_eq!(
        entries("guacd-line-case")[0].raw,
        format!("guacd[{}]: WARNING:\tguacd-line-case", std::process::id())
    );
}

/// 第三方套件最多只到 warn；本 workspace 的 crate 依 `LOG_LEVEL`。
#[test]
fn debugging_never_opens_third_party_crates() {
    for level in [
        LogLevel::Error,
        LogLevel::Warning,
        LogLevel::Info,
        LogLevel::Debug,
        LogLevel::Trace,
    ] {
        let marker = format!("filter-case-{level:?}");
        with_default(subscriber(level, Format::Web), || {
            // Identity spans are kept at every level.
            let _span =
                tracing::error_span!(target: "cracamole_web", "tunnel", conn = "c").entered();
            macro_rules! all {
                ($target:literal) => {
                    tracing::error!(target: $target, "{marker} {} ERROR", $target);
                    tracing::warn!(target: $target, "{marker} {} WARNING", $target);
                    tracing::info!(target: $target, "{marker} {} INFO", $target);
                    tracing::debug!(target: $target, "{marker} {} DEBUG", $target);
                    tracing::trace!(target: $target, "{marker} {} TRACE", $target);
                };
            }
            all!("cracamole_web::files");
            all!("russh::client");
            all!("russh_sftp");
            all!("webrtc");
        });
        let seen = entries(&format!("{marker} "));
        let count = |target: &str| seen.iter().filter(|entry| entry.target == target).count();
        let own = level as usize + 1;
        assert_eq!(count("cracamole_web::files"), own, "{level:?}");
        for other in ["russh::client", "russh_sftp", "webrtc"] {
            assert_eq!(count(other), own.min(2), "{level:?} {other}");
        }
        assert!(seen
            .iter()
            .all(|entry| entry.connection.as_deref() == Some("c")));
    }
}

#[test]
fn an_empty_log_level_is_the_default_and_an_invalid_one_is_refused() {
    assert_eq!(LogLevel::from_env_value(None), Some(LogLevel::Info));
    assert_eq!(LogLevel::from_env_value(Some("")), Some(LogLevel::Info));
    assert_eq!(
        LogLevel::from_env_value(Some("debug")),
        Some(LogLevel::Debug)
    );
    for invalid in [" ", "warn", "INFO", "guacd=trace"] {
        assert_eq!(LogLevel::from_env_value(Some(invalid)), None, "{invalid:?}");
    }
}
