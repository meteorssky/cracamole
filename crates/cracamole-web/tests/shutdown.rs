//! 以真正的執行檔驗證關機：未結束的 HTTP 連線不得讓程序無限期停留。
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(limit: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 對每種連線狀態送出 `signal`，程序必須在容器預設的 10 秒寬限內以 0 結束。
fn exits_with_open_connections(signal: &str) {
    for (state, sent) in [
        ("尚未送出任何資料", ""),
        ("請求標頭只送一半", "GET /health HTTP/1.1\r\nHost: x\r\n"),
        (
            "請求內容只送一半",
            "POST /api/login HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{",
        ),
        ("閒置的 keep-alive", "GET /health HTTP/1.1\r\nHost: x\r\n\r\n"),
    ] {
        let data = tempfile::tempdir().unwrap();
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut server = Server(
            Command::new(env!("CARGO_BIN_EXE_cracamole-web"))
                .env("CRACAMOLE_ADMIN_PASSWORD", "shutdown-test-password")
                .env("CRACAMOLE_HTTP_BIND", address.to_string())
                .env("CRACAMOLE_DATA_DIR", data.path())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut open = wait_for(Duration::from_secs(30), || TcpStream::connect(address).ok())
            .expect("server did not start");
        open.write_all(sent.as_bytes()).unwrap();
        if sent.ends_with("\r\n\r\n") {
            assert_ne!(open.read(&mut [0; 1024]).unwrap(), 0);
        }
        std::thread::sleep(Duration::from_millis(300));

        let pid = server.0.id().to_string();
        assert!(Command::new("kill")
            .args(["-s", signal, &pid])
            .status()
            .unwrap()
            .success());
        let status = wait_for(Duration::from_secs(9), || server.0.try_wait().unwrap())
            .unwrap_or_else(|| panic!("{signal}：{state}的連線讓程序無法結束"));
        assert_eq!(status.code(), Some(0), "{signal}：{state}");
        drop(open);
    }
}

#[test]
fn sigterm_exits_despite_unfinished_connections() {
    exits_with_open_connections("TERM");
}

#[test]
fn sigint_exits_despite_unfinished_connections() {
    exits_with_open_connections("INT");
}
