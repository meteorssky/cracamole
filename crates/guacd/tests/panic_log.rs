//! panic 的位置要進日誌緩衝區；payload 不進，原本的 hook 照常執行。
//! 獨立測試執行檔，因為 subscriber 與 panic hook 是整個程序共用的。

use guacd::logging::{init_web, recent_logs};
use std::sync::atomic::{AtomicUsize, Ordering};

static PREVIOUS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn a_panic_is_logged_with_its_place_but_without_its_payload() {
    std::panic::set_hook(Box::new(|_| {
        PREVIOUS.fetch_add(1, Ordering::SeqCst);
    }));
    init_web(guacd::config::LogLevel::Error);
    let line = line!() + 3;
    let outcome = std::thread::spawn(|| {
        let _span = tracing::error_span!("tunnel", conn = "panicking").entered();
        panic!("payload-{}", "do-not-log");
    })
    .join();
    assert!(outcome.is_err());
    assert_eq!(PREVIOUS.load(Ordering::SeqCst), 1, "the previous hook ran");

    let logs = recent_logs(None, None);
    let entry = logs
        .iter()
        .find(|entry| entry.message.starts_with("panic at "))
        .expect("panic line");
    assert!(
        entry.message.contains(&format!("panic_log.rs:{line}:")),
        "{}",
        entry.message
    );
    assert_eq!(entry.level, "ERROR");
    assert_eq!(entry.connection.as_deref(), Some("panicking"));
    assert!(logs.iter().all(|entry| !entry.raw.contains("do-not-log")));
}
