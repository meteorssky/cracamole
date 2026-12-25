//! `LOG_LEVEL` 的啟動行為（實際執行檔）：空字串等同預設，無效值拒絕啟動。

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

fn server(level: &str, data: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cracamole-web"));
    command
        .env("CRACAMOLE_ADMIN_PASSWORD", "fixture-admin-password-2026")
        .env("CRACAMOLE_HTTP_BIND", "127.0.0.1:0")
        .env("CRACAMOLE_DATA_DIR", data)
        .env("LOG_LEVEL", level)
        .env_remove("CRACAMOLE_MAX_FILE_BYTES")
        .env_remove("CRACAMOLE_TRUSTED_PROXIES")
        .env_remove("CRACAMOLE_WEBRTC")
        .env_remove("CRACAMOLE_TURN_URL")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

#[test]
fn an_empty_value_starts_at_info_and_logs_the_settings() {
    let data = tempfile::tempdir().unwrap();
    let mut child = server("", data.path()).spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (lines, received) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let line = loop {
        let line = received
            .recv_timeout(Duration::from_secs(30))
            .expect("no startup line");
        if line.contains("listening on") {
            break line;
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    for part in [
        "Z INFO    cracamole_web [-] cracamole web ",
        "log_level=INFO webrtc=off max_file_bytes=2147483648 trusted_proxies=none",
    ] {
        assert!(line.contains(part), "{line}");
    }
    assert!(!line.contains("fixture-admin-password"), "{line}");
}

#[test]
fn an_invalid_value_refuses_to_start() {
    let data = tempfile::tempdir().unwrap();
    let output = server("verbose", data.path()).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid LOG_LEVEL"));
}
