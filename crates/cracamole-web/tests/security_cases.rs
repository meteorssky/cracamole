//! 登入限流與 Host 檢查（透過完整路由）。

mod common;

use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    Router,
};
use common::*;
use cracamole_web::{
    media::MediaRegistry, parse_allowed_hosts, router, WebConfig, WebRtcConfig,
    DEFAULT_MAX_FILE_BYTES,
};
use serde_json::json;
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const PROXY: &str = "127.0.0.1:12345";
const ID: &str = "00000000-0000-0000-0000-000000000000";

async fn configured(
    directory: &Path,
    allowed_hosts: &str,
    secure_cookie: bool,
    trusted_proxies: &[&str],
) -> Router {
    router(WebConfig {
        username: "admin".into(),
        password: PASSWORD.into(),
        data_dir: directory.into(),
        secure_cookie,
        trusted_proxies: trusted_proxies.iter().map(|p| p.parse().unwrap()).collect(),
        allowed_hosts: parse_allowed_hosts(allowed_hosts).unwrap(),
        backend: "127.0.0.1:1".parse::<SocketAddr>().unwrap().into(),
        shutdown: CancellationToken::new(),
        media_registry: Arc::new(MediaRegistry::default()),
        max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        webrtc: WebRtcConfig {
            enabled: true,
            turn: None,
        },
    })
    .await
    .unwrap()
}

/// 經 `PROXY` 送出的登入請求；`headers` 是額外標頭。
async fn login(
    app: &Router,
    host: &str,
    origin: &str,
    password: &str,
    headers: &[(&str, &str)],
) -> StatusCode {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/login")
        .header("host", host)
        .header("origin", origin)
        .header("content-type", "application/json")
        .extension(ConnectInfo(PROXY.parse::<SocketAddr>().unwrap()));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = json!({"username":"admin","password":password}).to_string();
    app.clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap()
        .status()
}

async fn from(app: &Router, ip: &str, password: &str) -> StatusCode {
    login(app, "localhost", ORIGIN, password, &[("x-real-ip", ip)]).await
}

#[tokio::test]
async fn login_quota_is_per_ipv6_64_and_mapped_ipv4_and_resets_on_success() {
    let dir = tempfile::tempdir().unwrap();
    let app = configured(dir.path(), "", false, &["127.0.0.1"]).await;
    for host in 0..15 {
        let expected = if host < 10 {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::TOO_MANY_REQUESTS
        };
        let address = format!("2001:db8:1:2::{host:x}");
        assert_eq!(from(&app, &address, "wrong").await, expected, "{address}");
    }
    assert_eq!(
        from(&app, "2001:db8:1:3::1", PASSWORD).await,
        StatusCode::OK
    );

    for _ in 0..9 {
        assert_eq!(
            from(&app, "192.0.2.1", "wrong").await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        from(&app, "::ffff:192.0.2.1", PASSWORD).await,
        StatusCode::OK
    );
    for _ in 0..10 {
        assert_eq!(
            from(&app, "::ffff:192.0.2.1", "wrong").await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        from(&app, "192.0.2.1", PASSWORD).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// 每一類路由各取一個代表，外加不存在的路徑與不支援的方法。
fn routes() -> Vec<(&'static str, String)> {
    let mut routes: Vec<(&str, String)> = [
        ("GET", "/"),
        ("GET", "/assets/js/main.js"),
        ("POST", "/api/login"),
        ("POST", "/api/logout"),
        ("GET", "/api/session"),
        ("GET", "/api/protocols"),
        ("GET", "/api/connections"),
        ("POST", "/api/connections"),
        ("POST", "/api/connections/rename-group"),
        ("POST", "/api/connections/import"),
        ("POST", "/api/connections/export"),
        ("POST", "/api/connections/import-preview"),
        ("POST", "/api/identity-probe"),
        ("GET", "/api/keys"),
        ("GET", "/api/logs"),
        ("POST", "/api/sessions/x/files/list"),
        ("POST", "/api/sessions/x/files/ticket"),
        ("POST", "/api/sessions/x/files/uploads"),
        ("GET", "/api/downloads/x"),
        ("GET", "/no-such-path"),
        ("DELETE", "/"),
        ("GET", "/health/"),
    ]
    .map(|(method, path)| (method, path.to_owned()))
    .into();
    for (method, suffix) in [
        ("GET", ""),
        ("GET", "/tunnel"),
        ("POST", "/webrtc"),
        ("POST", "/certificate"),
        ("POST", "/host-key"),
    ] {
        routes.push((method, format!("/api/connections/{ID}{suffix}")));
    }
    routes
}

async fn get(
    app: &Router,
    method: &str,
    uri: &str,
    host: Option<&str>,
) -> axum::response::Response {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(host) = host {
        request = request.header("host", host);
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn every_route_except_health_rejects_a_foreign_host_with_an_actionable_page() {
    let dir = tempfile::tempdir().unwrap();
    let app = configured(dir.path(), "", false, &[]).await;
    for (method, path) in routes() {
        let response = get(&app, method, &path, Some("evil.example")).await;
        assert_eq!(
            response.status(),
            StatusCode::MISDIRECTED_REQUEST,
            "{method} {path}"
        );
        let allowed = get(&app, method, &path, Some("127.0.0.1:8080")).await;
        assert_ne!(
            allowed.status(),
            StatusCode::MISDIRECTED_REQUEST,
            "{method} {path}"
        );
    }
    for host in [Some("evil.example"), None] {
        let response = get(&app, "GET", "/health", host).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(
        get(&app, "GET", "/", None).await.status(),
        StatusCode::MISDIRECTED_REQUEST
    );
    // Origin 與 Host 一致也不能登入（DNS rebinding）。
    assert_eq!(
        login(&app, "evil.example", "http://evil.example", PASSWORD, &[]).await,
        StatusCode::MISDIRECTED_REQUEST
    );
    // absolute-form 請求目標與重複的 Host。
    let absolute = get(&app, "GET", "http://evil.example/", Some("localhost")).await;
    assert_eq!(absolute.status(), StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(
        login(
            &app,
            "localhost",
            ORIGIN,
            PASSWORD,
            &[("host", "localhost")]
        )
        .await,
        StatusCode::MISDIRECTED_REQUEST
    );

    let response = get(&app, "GET", "/", Some("secret-name.evil.example")).await;
    let headers = response.headers();
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert_eq!(headers["cache-control"], "no-store");
    assert!(headers.contains_key("content-security-policy"));
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains("CRACAMOLE_ALLOWED_HOSTS"));
    assert!(body.contains("重新啟動"));
    assert!(!body.contains("secret-name"));
}

#[tokio::test]
async fn configured_names_are_accepted_in_addition_to_local_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let app = configured(dir.path(), "cracamole.example.com", false, &[]).await;
    for host in [
        "Cracamole.Example.com.:8443",
        "localhost:8080",
        "[::1]:8080",
        "10.1.2.3",
    ] {
        let response = get(&app, "GET", "/", Some(host)).await;
        assert_eq!(response.status(), StatusCode::OK, "{host}");
    }
    assert_eq!(
        login(
            &app,
            "cracamole.example.com",
            "http://cracamole.example.com",
            PASSWORD,
            &[]
        )
        .await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn secure_cookie_rejects_http_origins_on_every_state_changing_path() {
    let dir = tempfile::tempdir().unwrap();
    let app = configured(dir.path(), "", true, &[]).await;
    assert_eq!(
        login(&app, "localhost", ORIGIN, PASSWORD, &[]).await,
        StatusCode::FORBIDDEN
    );
    let response = app
        .clone()
        .oneshot(request(
            "POST",
            "/api/login",
            None,
            "https://localhost",
            Body::from(json!({"username":"admin","password":PASSWORD}).to_string()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let draft = json!({"protocol":"ssh","hostname":"127.0.0.1","port":"1"}).to_string();
    for (method, path, body) in [
        ("POST", "/api/connections".into(), "{}".to_owned()),
        ("POST", "/api/connections/import".into(), "{}".into()),
        ("POST", "/api/identity-probe".into(), draft),
        (
            "POST",
            format!("/api/connections/{ID}/host-key"),
            "{}".into(),
        ),
        (
            "POST",
            format!("/api/connections/{ID}/webrtc"),
            r#"{"sdp":"x"}"#.into(),
        ),
        ("POST", "/api/keys".into(), "{}".into()),
        (
            "POST",
            "/api/sessions/x/files/list".into(),
            r#"{"path":"/"}"#.into(),
        ),
        ("POST", "/api/logout".into(), String::new()),
    ] {
        let path: String = path;
        for (origin, forbidden) in [(ORIGIN, true), ("https://localhost", false)] {
            let status = app
                .clone()
                .oneshot(request(
                    method,
                    &path,
                    Some(&cookie),
                    origin,
                    Body::from(body.clone()),
                ))
                .await
                .unwrap()
                .status();
            if forbidden {
                assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            } else {
                assert_ne!(status, StatusCode::FORBIDDEN, "{path}");
            }
        }
    }
}

async fn serve(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    address
}

/// 送出原始 HTTP/1.1 請求並回傳狀態行。
async fn status_line(address: SocketAddr, head: &str) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(format!("{head}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response = Vec::new();
    let mut chunk = [0; 512];
    while !response.windows(2).any(|w| w == b"\r\n") {
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(read, 0);
        response.extend_from_slice(&chunk[..read]);
    }
    let text = String::from_utf8_lossy(&response);
    text.lines().next().unwrap().to_owned()
}

#[tokio::test]
async fn real_connections_check_websocket_upgrades_and_absolute_form_targets() {
    let dir = tempfile::tempdir().unwrap();
    let address = serve(configured(dir.path(), "", false, &[]).await).await;
    let upgrade = |host: &str| {
        format!(
            "GET /api/connections/{ID}/tunnel HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: guacamole"
        )
    };
    assert!(status_line(address, &upgrade("evil.example"))
        .await
        .contains("421"));
    // 允許的 Host 走到登入檢查。
    assert!(status_line(address, &upgrade("localhost"))
        .await
        .contains("401"));
    for (head, expected) in [
        (
            "GET http://evil.example/ HTTP/1.1\r\nHost: localhost",
            "421",
        ),
        (
            "GET http://localhost/ HTTP/1.1\r\nHost: evil.example",
            "421",
        ),
        ("GET http://localhost/ HTTP/1.1\r\nHost: localhost", "200"),
        (
            "GET / HTTP/1.1\r\nHost: localhost\r\nHost: evil.example",
            "421",
        ),
        ("GET / HTTP/1.0", "421"),
    ] {
        let line = status_line(address, head).await;
        assert!(line.contains(expected), "{head:?}: {line}");
    }
}

/// 日誌緩衝區是整個程序共用的，因此兩種警告在同一個測試裡以專屬字串篩選。
#[tokio::test]
async fn warnings_are_rate_limited_and_never_repeat_forwarded_header_contents() {
    guacd::logging::init(guacd::config::LogLevel::Info);
    let dir = tempfile::tempdir().unwrap();
    let app = configured(dir.path(), "", false, &[]).await;
    for _ in 0..3 {
        let headers = [
            ("x-real-ip", "203.0.113.77"),
            ("x-forwarded-for", "forwarded-marker"),
        ];
        // 不受信任的標頭不影響來源，登入照常。
        assert_eq!(
            login(&app, "localhost", ORIGIN, PASSWORD, &headers).await,
            StatusCode::OK
        );
    }
    let long = format!("rebind-marker.{}.tail-marker", "a".repeat(200));
    for _ in 0..50 {
        get(&app, "GET", "/", Some(&long)).await;
    }
    let messages: Vec<String> = guacd::logging::recent_logs(Some(1000), None)
        .into_iter()
        .map(|entry| entry.message)
        .collect();
    let forwarding: Vec<_> = messages
        .iter()
        .filter(|m| m.contains("CRACAMOLE_TRUSTED_PROXIES"))
        .collect();
    assert_eq!(forwarding.len(), 1, "{messages:?}");
    assert!(messages
        .iter()
        .all(|m| !m.contains("203.0.113.77") && !m.contains("forwarded-marker")));
    let rejected: Vec<_> = messages
        .iter()
        .filter(|m| m.contains("rebind-marker"))
        .collect();
    assert_eq!(rejected.len(), 1, "{messages:?}");
    assert!(!rejected[0].contains("tail-marker"));
}
