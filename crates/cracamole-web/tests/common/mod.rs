//! `/api/keys` 測試共用工具。金鑰是 `proto-ssh` 的固定測試金鑰。
#![allow(dead_code)]

use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode},
    Router,
};
use cracamole_web::{media::MediaRegistry, router, WebConfig, WebRtcConfig};
use guac_session::{BoxFuture, Params, ProtocolPlugin, SessionCtx, SessionError};
use serde_json::{json, Value};
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Error as WsError},
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

pub const PASSWORD: &str = "correct-admin-password";
pub const ORIGIN: &str = "http://localhost";
pub const PASSPHRASE: &str = "fixture-passphrase-9f3a";
/// 送錯用的密語，同樣不得出現在任何回應。
pub const WRONG_PASSPHRASE: &str = "wrong-passphrase-5c1d";

pub const ED25519: &str = include_str!("../../../proto-ssh/tests/fixtures/ed25519");
pub const ED25519_ENCRYPTED: &str =
    include_str!("../../../proto-ssh/tests/fixtures/ed25519_encrypted");
pub const RSA: &str = include_str!("../../../proto-ssh/tests/fixtures/rsa");
pub const ED25519_FINGERPRINT: &str = "SHA256:UUsqOHmAtka8nB69of4MERG/IF8u1Q1SBKtkzFP4iYs";

/// 斷言文字不含任何測試私鑰內容、PEM 標記或密語。
pub fn assert_no_secrets(text: &str) {
    for marker in ["BEGIN", "PRIVATE KEY", PASSPHRASE, WRONG_PASSPHRASE] {
        assert!(!text.contains(marker), "leaked {marker}: {text}");
    }
    for key in [ED25519, ED25519_ENCRYPTED, RSA] {
        // 第一行 base64 只含各金鑰共通的格式標頭，仍一併檢查。
        for line in key.lines().filter(|line| !line.starts_with("-----")) {
            assert!(!text.contains(line), "leaked key material: {text}");
        }
    }
}

pub async fn app(directory: &Path, backend: SocketAddr) -> Router {
    router(WebConfig {
        username: "admin".into(),
        password: PASSWORD.into(),
        data_dir: directory.into(),
        secure_cookie: false,
        trusted_proxies: Vec::new(),
        allowed_hosts: Vec::new(),
        backend: backend.into(),
        shutdown: CancellationToken::new(),
        media_registry: Arc::new(MediaRegistry::default()),
        max_file_bytes: cracamole_web::DEFAULT_MAX_FILE_BYTES,
        webrtc: WebRtcConfig {
            enabled: true,
            turn: None,
        },
    })
    .await
    .unwrap()
}

/// 不需要 daemon 的測試。
pub async fn offline_app(directory: &Path) -> Router {
    app(directory, "127.0.0.1:1".parse().unwrap()).await
}

pub fn request(
    method: &str,
    path: &str,
    cookie: Option<&str>,
    origin: &str,
    body: Body,
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost")
        .header("origin", origin)
        .header("content-type", "application/json")
        .extension(ConnectInfo(
            "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
        ));
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    request.body(body).unwrap()
}

/// 送出請求。除登入外，每個回應的標頭與內容都檢查不含機密。
pub async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert_no_secrets(&format!("{headers:?}"));
    assert_no_secrets(&String::from_utf8_lossy(&bytes));
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// 已登入的用戶端。
pub struct Client {
    pub app: Router,
    pub cookie: String,
}

impl Client {
    pub async fn login(app: Router) -> Self {
        let body = json!({"username":"admin","password":PASSWORD}).to_string();
        let (status, headers, _) = send(
            &app,
            request("POST", "/api/login", None, ORIGIN, Body::from(body)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let cookie = headers["set-cookie"].to_str().unwrap();
        let cookie = cookie.split(';').next().unwrap().to_owned();
        Self { app, cookie }
    }

    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
        self.raw(method, path, body).await
    }

    pub async fn raw(&self, method: &str, path: &str, body: Body) -> (StatusCode, Value) {
        let (status, _, value) = send(
            &self.app,
            request(method, path, Some(&self.cookie), ORIGIN, body),
        )
        .await;
        (status, value)
    }

    pub async fn add_key(&self, name: &str, key: &str, passphrase: Option<&str>) -> Value {
        let (status, value) = self
            .call(
                "POST",
                "/api/keys",
                Some(json!({"name":name,"private_key":key,"passphrase":passphrase})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        value
    }

    pub async fn add_connection(&self, name: &str, params: Value) -> Value {
        let (status, value) = self
            .call(
                "POST",
                "/api/connections",
                Some(json!({"name":name,"protocol":"ssh","params":params})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        value
    }

    /// 以真實 TCP 開啟隧道；被拒時回傳 HTTP 狀態與 JSON 錯誤。
    pub async fn open_tunnel(&self, id: &str) -> Result<(), (u16, Value)> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web = listener.local_addr().unwrap();
        let app = self.app.clone();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let mut request = format!("ws://{web}/api/connections/{id}/tunnel")
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert("origin", format!("http://{web}").parse().unwrap());
        headers.insert("cookie", self.cookie.parse().unwrap());
        headers.insert("sec-websocket-protocol", "guacamole".parse().unwrap());
        let result = tokio::time::timeout(Duration::from_secs(5), connect_async(request))
            .await
            .unwrap();
        server.abort();
        match result {
            Ok(_) => Ok(()),
            Err(WsError::Http(response)) => {
                let body = response.body().clone().unwrap_or_default();
                assert_no_secrets(&String::from_utf8_lossy(&body));
                Err((
                    response.status().as_u16(),
                    serde_json::from_slice(&body).unwrap_or(Value::Null),
                ))
            }
            Err(error) => panic!("unexpected tunnel error: {error}"),
        }
    }
}

/// 冒充 SSH 外掛，回報 daemon 實際收到的參數。它刻意宣告 `key-id`，
/// 以便確認 web 層不會轉送。
struct Spy(tokio::sync::mpsc::Sender<Params>);

impl ProtocolPlugin for Spy {
    fn name(&self) -> &'static str {
        "ssh"
    }
    fn arg_names(&self) -> &'static [&'static str] {
        &[
            "hostname",
            "username",
            "password",
            "private-key",
            "passphrase",
            "key-id",
        ]
    }
    fn run(&self, _ctx: SessionCtx, params: Params) -> BoxFuture<Result<(), SessionError>> {
        let captured = self.0.clone();
        Box::pin(async move {
            captured.send(params).await.unwrap();
            Ok(())
        })
    }
}

/// 啟動帶 [`Spy`] 的 TCP daemon。
pub async fn spy_daemon() -> (SocketAddr, tokio::sync::mpsc::Receiver<Params>) {
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = backend.local_addr().unwrap();
    let (captured, capture) = tokio::sync::mpsc::channel(4);
    tokio::spawn(guacd::serve(
        backend,
        Arc::new(guacd::Registry::new().with(Spy(captured))),
        guacd::ServerConfig::default(),
        CancellationToken::new(),
    ));
    (address, capture)
}
