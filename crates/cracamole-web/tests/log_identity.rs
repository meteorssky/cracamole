//! trace 等級下的完整路徑：web → 行程內 daemon → 真正的 SSH 外掛 → SFTP。
//! 驗證兩條同時存在的 tunnel 各層識別一致且不混淆、檔案傳輸失敗的步驟與等級，
//! 以及日誌不含檔名、路徑、內容、ticket、upload id 與密碼。
//! 獨立測試執行檔，因為 subscriber 是整個程序共用的。

/// proto-ssh 測試用的記憶體內 SFTP 伺服器。
#[allow(dead_code)]
#[path = "../../proto-ssh/tests/common/sftp.rs"]
mod sftp;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    Router,
};
use cracamole_web::{media::MediaRegistry, router, BackendLink, WebConfig, WebRtcConfig};
use futures_util::StreamExt;
use guac_protocol::Parser;
use guacd::logging::{recent_logs, LogEntry};
use russh::keys::PrivateKey;
use russh::server::{self, Auth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use serde_json::{json, Value};
use sftp::{Fs, Node, Subsystem, HOME};
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const HOST_KEY: &str = include_str!("../../proto-ssh/tests/fixtures/ed25519");
const ADMIN: &str = "zz-admin-password-7c1e";
const SSH_PASSWORD: &str = "zz-ssh-password-91ab";
const ORIGIN: &str = "http://localhost";
/// 檔名、路徑與內容都帶這個記號；日誌裡不得出現。
const MARK: &str = "zz-private";

struct Web {
    app: Router,
    cookie: String,
    address: SocketAddr,
    _data: tempfile::TempDir,
}

struct Tunnel {
    socket: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    conn: String,
    sid: String,
}

async fn web() -> Web {
    let data = tempfile::tempdir().unwrap();
    let shutdown = CancellationToken::new();
    let (daemon, incoming) = mpsc::channel(8);
    tokio::spawn(guacd::serve_streams(
        incoming,
        Arc::new(guacd::Registry::builtin()),
        guacd::ServerConfig::default(),
        shutdown.clone(),
    ));
    let app = router(WebConfig {
        username: "admin".into(),
        password: ADMIN.into(),
        data_dir: data.path().into(),
        secure_cookie: false,
        trusted_proxies: Vec::new(),
        allowed_hosts: Vec::new(),
        backend: BackendLink::Memory(daemon),
        shutdown,
        media_registry: Arc::new(MediaRegistry::default()),
        webrtc: WebRtcConfig {
            enabled: false,
            turn: None,
        },
        max_file_bytes: cracamole_web::DEFAULT_MAX_FILE_BYTES,
    })
    .await
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = app
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let mut web = Web {
        app,
        cookie: String::new(),
        address,
        _data: data,
    };
    let response = web
        .send(
            "POST",
            "/api/login",
            Body::from(json!({"username":"admin","password":ADMIN}).to_string()),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    web.cookie = cookie.split(';').next().unwrap().to_owned();
    web
}

impl Web {
    fn request(&self, method: &str, path: &str) -> axum::http::request::Builder {
        Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("origin", ORIGIN)
            .header("content-type", "application/json")
            .header("cookie", &self.cookie)
            .extension(ConnectInfo(
                "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
            ))
    }

    async fn send(&self, method: &str, path: &str, body: Body) -> axum::response::Response {
        let request = self.request(method, path).body(body).unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn json(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self.send(method, path, Body::from(body.to_string())).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 22).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// 一條到 `server` 的 SSH tunnel，終端機已出現歡迎訊息。
    async fn tunnel(&self, server: &TestServer) -> Tunnel {
        let params = json!({
            "hostname": "127.0.0.1",
            "port": server.port.to_string(),
            "host-key": server.host_key,
            "username": "alice",
            "password": SSH_PASSWORD,
            "enable-sftp": "true",
        });
        let (status, created) = self
            .json(
                "POST",
                "/api/connections",
                json!({"name":"host","protocol":"ssh","params":params}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let conn = created["id"].as_str().unwrap().to_owned();
        let mut request = format!("ws://{}/api/connections/{conn}/tunnel", self.address)
            .into_client_request()
            .unwrap();
        for (name, value) in [
            ("origin", format!("http://{}", self.address)),
            ("cookie", self.cookie.clone()),
            ("sec-websocket-protocol", "guacamole".to_string()),
        ] {
            request.headers_mut().insert(name, value.parse().unwrap());
        }
        let (mut socket, _) = connect_async(request).await.unwrap();
        let Some(Ok(Message::Text(text))) = socket.next().await else {
            panic!("no connection id");
        };
        let mut parser = Parser::new();
        parser.feed(text.as_bytes()).unwrap();
        let sid = parser.next_instruction().unwrap().args[0].clone();
        Tunnel { socket, conn, sid }
    }
}

/// 密碼驗證、回顯歡迎訊息的 shell，以及假的（或拒絕的）`sftp` 子系統。
#[derive(Clone)]
struct Ssh(Subsystem);

struct SshClient {
    sftp: Subsystem,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

struct TestServer {
    port: u16,
    host_key: String,
}

async fn start_server(sftp: Subsystem) -> TestServer {
    let host_key = PrivateKey::from_openssh(HOST_KEY).unwrap();
    // known_hosts 欄位只要演算法與金鑰，不帶註解。
    let public = host_key.public_key().to_openssh().unwrap();
    let public = public
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(server::Config {
        keys: vec![host_key],
        ..Default::default()
    });
    let mut server = Ssh(sftp);
    tokio::spawn(async move {
        let _ = server.run_on_socket(config, &listener).await;
    });
    TestServer {
        port,
        host_key: public,
    }
}

impl server::Server for Ssh {
    type Handler = SshClient;
    fn new_client(&mut self, _: Option<SocketAddr>) -> SshClient {
        SshClient {
            sftp: self.0.clone(),
            channels: HashMap::new(),
        }
    }
}

impl server::Handler for SshClient {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "alice" && password == SSH_PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&channel);
        session.channel_success(channel)?;
        session.data(channel, b"Welcome\r\n$ ".to_vec())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match self.channels.remove(&channel) {
            Some(stream) if self.sftp.accepts() => {
                session.channel_success(channel)?;
                self.sftp.serve(stream.into_stream());
                Ok(())
            }
            _ => session.channel_failure(channel),
        }
    }
}

impl Tunnel {
    fn url(&self, tail: &str) -> String {
        format!(
            "/api/sessions/{}/files/{tail}",
            self.sid.replace('$', "%24")
        )
    }

    fn short(&self) -> String {
        guacd::logging::short_id(&self.sid)
    }

    fn lines(&self) -> Vec<LogEntry> {
        recent_logs(Some(1000), None)
            .into_iter()
            .filter(|entry| entry.connection.as_deref() == Some(self.conn.as_str()))
            .collect()
    }

    /// 等到這條 tunnel 出現含 `text` 的一行。
    async fn line(&self, text: &str) -> LogEntry {
        for _ in 0..500 {
            if let Some(entry) = self.lines().into_iter().find(|e| e.message.contains(text)) {
                return entry;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "no line with {text:?}:\n{}",
            self.lines()
                .iter()
                .map(|e| e.raw.clone())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    async fn close(mut self) {
        let _ = self.socket.close(None).await;
        while let Some(Ok(_)) = self.socket.next().await {}
    }
}

/// 上傳 `data` 到 `path`；回傳最後一個回應的狀態與 upload id。
async fn upload(web: &Web, tunnel: &Tunnel, path: &str, data: &[u8]) -> (StatusCode, String) {
    let (status, created) = web
        .json(
            "POST",
            &tunnel.url("uploads"),
            json!({"path":path,"size":data.len(),"overwrite":false}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["upload_id"].as_str().unwrap().to_owned();
    assert!(created["transfer"].as_u64().unwrap() > 0);
    let request = web
        .request("POST", &tunnel.url(&format!("uploads/{id}/chunk")))
        .header("x-cracamole-offset", "0")
        .body(Body::from(Bytes::copy_from_slice(data)))
        .unwrap();
    let chunk = web.app.clone().oneshot(request).await.unwrap();
    if chunk.status() != StatusCode::OK {
        return (chunk.status(), id);
    }
    let (status, _) = web
        .json(
            "POST",
            &tunnel.url(&format!("uploads/{id}/complete")),
            Value::Null,
        )
        .await;
    (status, id)
}

/// 下載 `path`；回傳 ticket 與下載回應（開檔失敗時只有狀態）。
async fn download(web: &Web, tunnel: &Tunnel, path: &str) -> (String, StatusCode, Option<Bytes>) {
    let (status, issued) = web
        .json("POST", &tunnel.url("ticket"), json!({ "path": path }))
        .await;
    if status != StatusCode::OK {
        return (String::new(), status, None);
    }
    let ticket = issued["ticket"].as_str().unwrap().to_owned();
    let response = web
        .send("GET", &format!("/api/downloads/{ticket}"), Body::empty())
        .await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 22).await.ok();
    (ticket, status, body)
}

#[tokio::test]
async fn one_identity_through_every_layer_and_nothing_private_in_the_log() {
    guacd::logging::init_web(guacd::config::LogLevel::Trace);
    let fs = Fs::default();
    let content = format!("{MARK}-content").repeat(5000);
    let file = |name: &str| format!("{HOME}/{MARK}-{name}");
    fs.file(&file("download"), content.as_bytes());
    fs.add(format!("{HOME}/{MARK}-dir"), Node::Dir, 0o755);
    let working = start_server(Subsystem::Fake(fs.clone())).await;
    let refusing = start_server(Subsystem::Refused).await;
    let web = web().await;
    let first = web.tunnel(&working).await;
    let second = web.tunnel(&refusing).await;
    assert_ne!(first.short(), second.short());
    let mut secrets = vec![
        MARK.to_string(),
        ADMIN.to_string(),
        SSH_PASSWORD.to_string(),
        HOME.to_string(),
        first.sid.clone(),
        second.sid.clone(),
    ];

    // ---- 成功 ----
    let (status, id) = upload(&web, &first, &file("upload"), content.as_bytes()).await;
    assert_eq!(status, StatusCode::CREATED);
    secrets.push(id);
    assert_eq!(fs.data(&file("upload")).unwrap(), content.as_bytes());
    let started = first.line("upload started: bytes=").await;
    let done = first.line("upload completed: bytes=").await;
    assert_eq!(
        (started.level.as_str(), done.level.as_str()),
        ("INFO", "INFO")
    );
    assert!(done.message.contains("duration_ms=") && done.message.contains("average_kib_s="));
    assert_eq!(started.transfer, done.transfer);
    assert!(started.transfer.is_some());

    let (ticket, status, body) = download(&web, &first, &file("download")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap(), content.as_bytes());
    secrets.push(ticket);
    let done = first.line("download completed: bytes=").await;
    assert_eq!(done.level, "INFO");
    assert_ne!(done.transfer, started.transfer);
    assert_eq!(
        first.line("download started: bytes=").await.transfer,
        done.transfer
    );

    // ---- 使用者可預期的拒絕是 info ----
    let (status, _) = web
        .json(
            "POST",
            &first.url("uploads"),
            json!({"path":file("upload"),"size":1,"overwrite":false}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let line = first.line("upload rejected: step=stat error=exists").await;
    assert_eq!(line.level, "INFO");
    let (_, status, _) = download(&web, &first, &file("missing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let line = first
        .line("download rejected: step=stat error=not-found sftp=NoSuchFile")
        .await;
    assert_eq!(line.level, "INFO");
    // 上層資料夾不存在：遠端在開檔時拒絕。
    let (status, id) = upload(&web, &first, &format!("{HOME}/{MARK}-no/{MARK}"), b"x").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    secrets.push(id);
    let line = first
        .line("upload rejected: step=open error=not-found sftp=NoSuchFile")
        .await;
    assert_eq!(line.level, "INFO");

    // ---- 遠端失敗是 warn，含步驟與狀態名稱 ----
    fs.lock().error_at = Some(0);
    let (ticket, status, body) = download(&web, &first, &file("download")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_none(), "truncated");
    secrets.push(ticket);
    let line = first
        .line("download failed: step=read error=failed sftp=Failure")
        .await;
    assert_eq!(line.level, "WARNING");
    fs.lock().error_at = None;

    let next_rename = fs.lock().renames + 1;
    fs.lock().failing_renames.insert(next_rename);
    let (status, id) = upload(&web, &first, &file("rename"), b"data").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    secrets.push(id);
    let line = first
        .line("upload failed: step=rename error=failed sftp=Failure")
        .await;
    assert_eq!(line.level, "WARNING");
    assert_eq!(
        first
            .lines()
            .iter()
            .filter(|e| e.level == "WARNING" && e.transfer == line.transfer)
            .count(),
        1,
        "one failure, one warning"
    );

    // ---- subsystem 被拒 ----
    let (status, _) = web
        .json("POST", &second.url("list"), json!({ "path": null }))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let line = second
        .line("list failed: step=subsystem error=unavailable sftp=Refused")
        .await;
    assert_eq!(line.level, "WARNING");
    let (status, _) = web
        .json(
            "POST",
            &second.url("uploads"),
            json!({"path":file("x"),"size":1,"overwrite":false}),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    second
        .line("upload failed: step=subsystem error=unavailable")
        .await;

    // ---- 四層同一組識別 ----
    for tunnel in [&first, &second] {
        tunnel.line("SSH authentication successful.").await;
        let lines = tunnel.lines();
        for target in [
            "cracamole_web::tunnel",
            "guacd::server",
            "proto_ssh::session",
            "proto_ssh::sftp::link",
            "cracamole_web::files",
        ] {
            let found: Vec<_> = lines.iter().filter(|e| e.target == target).collect();
            assert!(!found.is_empty(), "no {target} line");
            // 握手前的行還沒有工作階段；其後都必須相同。
            assert!(
                found
                    .iter()
                    .any(|e| e.session.as_deref() == Some(tunnel.short().as_str())),
                "{target}"
            );
        }
        for entry in &lines {
            assert!(
                entry.session.is_none() || entry.session.as_deref() == Some(&tunnel.short()),
                "{}",
                entry.raw
            );
        }
    }
    let (first_conn, second_conn) = (first.conn.clone(), second.conn.clone());
    let (first_sid, second_sid) = (first.short(), second.short());

    // ---- 其他補上的事件 ----
    let (status, _) = web
        .json(
            "PUT",
            &format!("/api/connections/{first_conn}"),
            json!({"name":"renamed","protocol":"ssh","params":{"hostname":"127.0.0.1"}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    first.close().await;
    second.close().await;
    let response = web.send("POST", "/api/logout", Body::empty()).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    tokio::time::sleep(Duration::from_millis(500)).await;

    let logs = recent_logs(Some(1000), None);
    assert!(logs.len() < 1000, "nothing was dropped from the buffer");
    for (conn, sid) in [(&first_conn, &first_sid), (&second_conn, &second_sid)] {
        assert!(logs.iter().any(|e| e.connection.as_ref() == Some(conn)
            && e.session.as_ref() == Some(sid)
            && e.message.starts_with("web tunnel closed: ")
            && e.message.contains("reason=browser-closed")));
    }
    for message in [
        format!("connection updated: {first_conn}"),
        "web logout".into(),
    ] {
        assert!(logs.iter().any(|e| e.message == message), "{message}");
    }
    for entry in &logs {
        for secret in &secrets {
            assert!(
                !entry.raw.contains(secret) && !entry.message.contains(secret),
                "leaked {secret}: {}",
                entry.raw
            );
        }
    }
}

/// daemon 不回應時，握手逾時要留下紀錄。
#[tokio::test]
async fn a_daemon_that_never_answers_is_logged() {
    guacd::logging::init_web(guacd::config::LogLevel::Trace);
    let data = tempfile::tempdir().unwrap();
    let (daemon, mut incoming) = mpsc::channel(8);
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Some(item) = incoming.recv().await {
            held.push(item);
        }
    });
    let app = router(WebConfig {
        username: "admin".into(),
        password: ADMIN.into(),
        data_dir: data.path().into(),
        secure_cookie: false,
        trusted_proxies: Vec::new(),
        allowed_hosts: Vec::new(),
        backend: BackendLink::Memory(daemon),
        shutdown: CancellationToken::new(),
        media_registry: Arc::new(MediaRegistry::default()),
        webrtc: WebRtcConfig {
            enabled: false,
            turn: None,
        },
        max_file_bytes: cracamole_web::DEFAULT_MAX_FILE_BYTES,
    })
    .await
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = app
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let mut web = Web {
        app,
        cookie: String::new(),
        address,
        _data: data,
    };
    let response = web
        .send(
            "POST",
            "/api/login",
            Body::from(json!({"username":"admin","password":ADMIN}).to_string()),
        )
        .await;
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    web.cookie = cookie.split(';').next().unwrap().to_owned();
    let (_, created) = web
        .json(
            "POST",
            "/api/connections",
            json!({"name":"n","protocol":"ssh","params":{"hostname":"h"}}),
        )
        .await;
    let conn = created["id"].as_str().unwrap().to_owned();
    let mut request = format!("ws://{address}/api/connections/{conn}/tunnel")
        .into_client_request()
        .unwrap();
    for (name, value) in [
        ("origin", format!("http://{address}")),
        ("cookie", web.cookie.clone()),
        ("sec-websocket-protocol", "guacamole".to_string()),
    ] {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    let attempt = tokio::spawn(connect_async(request));
    // 快轉 15 秒的握手時限。
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::pause();
    assert!(attempt.await.unwrap().is_err());
    let logs = recent_logs(Some(1000), None);
    let line = logs
        .iter()
        .find(|e| {
            e.connection.as_ref() == Some(&conn) && e.message.contains("handshake with the daemon")
        })
        .expect("timeout line");
    assert_eq!(line.level, "WARNING");
}
