//! 服務迴圈（`serve`）的連線逾時、數量上限與關機行為。時限全部用注入的小值。

mod common;

use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo,
    },
    routing::{get, post},
    Router,
};
use common::{offline_app, ORIGIN, PASSWORD};
use cracamole_web::serve::{serve, Limits};
use futures_util::{SinkExt, StreamExt};
use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};
use tokio_util::sync::CancellationToken;

/// 注入的逾時值。
const SHORT: Duration = Duration::from_millis(500);
/// 判定「沒有被關閉」之前觀察的時間，明顯長於 [`SHORT`]。
const LONGER: Duration = Duration::from_millis(1500);
/// 任何預期會發生的事的等待上限。
const PATIENCE: Duration = Duration::from_secs(10);

fn short() -> Limits {
    Limits {
        header_read_timeout: SHORT,
        body_read_timeout: SHORT,
        ..Limits::default()
    }
}

/// 長時限，讓上限測試的連線不會自己過期。
fn capped(total: usize, per_ip: usize) -> Limits {
    Limits {
        header_read_timeout: Duration::from_secs(60),
        body_read_timeout: Duration::from_secs(60),
        max_connections: total,
        max_connections_per_ip: per_ip,
    }
}

struct Server {
    address: SocketAddr,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_with(app: Router, limits: Limits, trusted: &[&str]) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let shutdown = CancellationToken::new();
    let trusted = trusted.iter().map(|ip| ip.parse().unwrap()).collect();
    let task = tokio::spawn(serve(listener, app, trusted, limits, shutdown.clone()));
    Server {
        address,
        shutdown,
        task,
    }
}

async fn start(limits: Limits) -> Server {
    start_with(test_app(), limits, &[]).await
}

async fn echo(mut socket: WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        let Message::Text(text) = message else {
            continue;
        };
        if text.as_str() == "bye" || socket.send(Message::Text(text)).await.is_err() {
            break;
        }
    }
}

fn test_app() -> Router {
    Router::new()
        .route("/", get(|| async { "ok" }))
        .route(
            "/peer",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }),
        )
        .route(
            "/slow",
            get(|| async {
                sleep(LONGER).await;
                "done"
            }),
        )
        .route(
            "/download",
            get(|| async {
                Body::from_stream(futures_util::stream::unfold(0u8, |n| async move {
                    if n == 6 {
                        return None;
                    }
                    sleep(Duration::from_millis(250)).await;
                    Some((Ok::<_, std::io::Error>(Bytes::from_static(b"part")), n + 1))
                }))
            }),
        )
        .route("/large", get(|| async { vec![b'x'; 16 * 1024 * 1024] }))
        .route(
            "/upload",
            post(|body: Bytes| async move { body.len().to_string() }),
        )
        .route("/panic", get(panics))
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async move { ws.on_upgrade(echo) }),
        )
}

async fn panics() -> &'static str {
    panic!("intentional test panic")
}

async fn connect(server: &Server, sent: &str) -> TcpStream {
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(sent.as_bytes()).await.unwrap();
    stream
}

async fn connect_from(server: &Server, source: &str) -> TcpStream {
    let socket = TcpSocket::new_v4().unwrap();
    let source: IpAddr = source.parse().unwrap();
    socket.bind(SocketAddr::new(source, 0)).unwrap();
    socket.connect(server.address).await.unwrap()
}

/// 讀到對方關閉為止；回傳收到的資料。逾 [`PATIENCE`] 視為沒有關閉。
async fn read_to_close(stream: &mut TcpStream) -> String {
    let mut data = Vec::new();
    // 重置也是關閉。
    let _ = timeout(PATIENCE, stream.read_to_end(&mut data))
        .await
        .expect("connection was not closed");
    String::from_utf8_lossy(&data).into_owned()
}

/// 讀一個回應（標頭加 `Content-Length` 的內容），連線保持開啟。
async fn read_response(stream: &mut TcpStream) -> String {
    let mut data = Vec::new();
    loop {
        let text = String::from_utf8_lossy(&data).into_owned();
        if let Some(end) = text.find("\r\n\r\n") {
            let length: usize = text[..end]
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().parse().unwrap())
                })
                .unwrap_or(0);
            if text.len() >= end + 4 + length {
                return text;
            }
        }
        let mut chunk = [0; 4096];
        let read = timeout(PATIENCE, stream.read(&mut chunk))
            .await
            .expect("no response")
            .unwrap();
        assert_ne!(read, 0, "closed before a full response: {text}");
        data.extend_from_slice(&chunk[..read]);
    }
}

async fn assert_open(stream: &mut TcpStream) {
    let read = timeout(Duration::from_millis(200), stream.read(&mut [0; 1])).await;
    assert!(read.is_err(), "connection should still be open: {read:?}");
}

async fn assert_refused(server: &Server) {
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    assert_eq!(read_to_close(&mut stream).await, "");
}

const GET: &str = "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n";

/// 回傳一條已確認取得額度的 keep-alive 連線；額度歸還是非同步的，因此重試。
async fn admitted(server: &Server) -> TcpStream {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let mut stream = TcpStream::connect(server.address).await.unwrap();
        let mut chunk = [0; 4096];
        if stream.write_all(GET.as_bytes()).await.is_ok() {
            if let Ok(Ok(read @ 1..)) = timeout(PATIENCE, stream.read(&mut chunk)).await {
                assert!(chunk[..read].starts_with(b"HTTP/1.1 200"));
                return stream;
            }
        }
        assert!(Instant::now() < deadline, "quota was not released");
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn silent_and_partial_connections_are_closed() {
    let server = start(short()).await;
    for sent in [
        "",
        "PRI",
        "PRI * HTTP/2.0\r\n",
        "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n",
        "GET /health HTTP/1.1\r\nHost: localhost\r\n",
    ] {
        let started = Instant::now();
        let mut stream = connect(&server, sent).await;
        read_to_close(&mut stream).await;
        assert!(started.elapsed() < SHORT * 4, "{sent:?}");
    }
}

#[tokio::test]
async fn a_header_sent_byte_by_byte_shares_one_deadline() {
    let server = start(short()).await;
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    let started = Instant::now();
    // 全部送完需要數秒；單一位元組都在時限內到達也不得延長總時限。
    for byte in GET.bytes() {
        if stream.write_all(&[byte]).await.is_err() {
            break;
        }
        let mut reply = [0; 64];
        match timeout(Duration::from_millis(100), stream.read(&mut reply)).await {
            Err(_) => {}
            Ok(Ok(0) | Err(_)) => break,
            Ok(Ok(read)) => panic!(
                "unexpected reply: {}",
                String::from_utf8_lossy(&reply[..read])
            ),
        }
    }
    assert!(started.elapsed() >= SHORT - Duration::from_millis(50));
    assert!(started.elapsed() < SHORT * 4);
}

#[tokio::test]
async fn an_idle_keep_alive_connection_is_reused_then_closed() {
    let server = start(Limits {
        header_read_timeout: Duration::from_secs(1),
        ..short()
    })
    .await;
    let mut stream = connect(&server, GET).await;
    assert!(read_response(&mut stream).await.ends_with("ok"));
    for _ in 0..3 {
        // 每次閒置都短於時限，但累計超過。
        sleep(Duration::from_millis(400)).await;
        stream.write_all(GET.as_bytes()).await.unwrap();
        assert!(read_response(&mut stream).await.ends_with("ok"));
    }
    let idle = Instant::now();
    assert_eq!(read_to_close(&mut stream).await, "");
    assert!(idle.elapsed() >= Duration::from_millis(900));
    assert!(idle.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn connect_info_is_the_direct_peer() {
    let server = start(short()).await;
    let mut stream = connect(&server, "GET /peer HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
    let local = stream.local_addr().unwrap();
    assert!(read_response(&mut stream)
        .await
        .ends_with(&local.to_string()));
}

fn login_head(path: &str, length: usize) -> String {
    format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nOrigin: {ORIGIN}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n")
}

#[tokio::test]
async fn an_unfinished_unauthenticated_body_gets_408_and_the_connection_closes() {
    let directory = tempfile::tempdir().unwrap();
    let server = start_with(
        offline_app(directory.path()).await,
        Limits {
            // 標頭時限遠長於內容時限，確認是內容時限生效。
            header_read_timeout: Duration::from_secs(60),
            body_read_timeout: SHORT,
            ..Limits::default()
        },
        &[],
    )
    .await;
    for path in ["/api/login", "/api/connections/x/webrtc"] {
        let started = Instant::now();
        let mut stream = connect(&server, &(login_head(path, 100) + "{")).await;
        let response = read_to_close(&mut stream).await;
        assert!(response.starts_with("HTTP/1.1 408"), "{path}: {response}");
        assert!(response.contains("請求內容傳送逾時"), "{path}");
        assert!(started.elapsed() < SHORT * 4, "{path}");
    }

    // 逐位元組慢送內容同樣只有一個總時限。
    let mut stream = connect(&server, &login_head("/api/login", 100)).await;
    let (mut reader, mut writer) = stream.split();
    let started = Instant::now();
    let mut response = Vec::new();
    tokio::select! {
        _ = timeout(PATIENCE, reader.read_to_end(&mut response)) => {}
        _ = async {
            loop {
                sleep(Duration::from_millis(100)).await;
                if writer.write_all(b" ").await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => {}
    }
    assert!(response.starts_with(b"HTTP/1.1 408"));
    assert!(started.elapsed() < SHORT * 4);

    // 分兩次送但在時限內完成的登入照常成功，連線可重用。
    let body = format!(r#"{{"username":"admin","password":"{PASSWORD}"}}"#);
    let mut stream = connect(&server, &login_head("/api/login", body.len())).await;
    sleep(Duration::from_millis(100)).await;
    stream.write_all(body.as_bytes()).await.unwrap();
    let response = read_response(&mut stream).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.to_ascii_lowercase().contains("set-cookie:"));

    // 超過大小上限仍回 413。
    let mut stream = connect(&server, &login_head("/api/login", 200_000)).await;
    let _ = stream.write_all(&vec![b' '; 200_000]).await;
    let mut head = [0; 12];
    timeout(PATIENCE, stream.read_exact(&mut head))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&head, b"HTTP/1.1 413");

    // 不讀內容就回應的路由，送出回應後也不得停留。
    let mut stream = connect(&server, &(login_head("/api/connections", 100) + "{")).await;
    assert!(read_to_close(&mut stream).await.starts_with("HTTP/1.1 401"));
}

#[tokio::test]
async fn long_websockets_slow_downloads_and_slow_uploads_are_not_cut() {
    let server = start(short()).await;

    let (mut socket, _) = connect_async(format!("ws://{}/ws", server.address))
        .await
        .unwrap();

    let mut download = connect(&server, "GET /download HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
    let mut large = connect(&server, "GET /large HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
    // 需要登入的內容讀取（上傳、匯入）沒有這一層總時限。
    let mut upload = connect(
        &server,
        "POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\nab",
    )
    .await;

    let mut data = Vec::new();
    timeout(PATIENCE, async {
        // 分段回應以長度 0 的區塊結束。
        while !data.ends_with(b"\r\n0\r\n\r\n") {
            let mut chunk = [0; 4096];
            let read = download.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0, "download was cut");
            data.extend_from_slice(&chunk[..read]);
        }
    })
    .await
    .unwrap();
    assert_eq!(String::from_utf8_lossy(&data).matches("part").count(), 6);

    // 到這裡已超過所有時限；慢速讀取的下載與上傳仍在。
    assert!(read_response(&mut large).await.len() > 16 * 1024 * 1024);
    upload.write_all(b"cd").await.unwrap();
    assert!(read_response(&mut upload).await.ends_with("\r\n\r\n4"));

    socket
        .send(ClientMessage::text("still here"))
        .await
        .unwrap();
    let reply = timeout(PATIENCE, socket.next()).await.unwrap();
    assert_eq!(reply.unwrap().unwrap().to_text().unwrap(), "still here");
}

#[tokio::test]
async fn connections_over_the_total_limit_are_closed_without_stopping_accept() {
    let server = start(capped(3, 100)).await;
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(admitted(&server).await);
    }
    for _ in 0..5 {
        assert_refused(&server).await;
    }
    for stream in &mut held {
        assert_open(stream).await;
    }
    held.pop();
    held.push(admitted(&server).await);
    assert_refused(&server).await;
}

#[tokio::test]
async fn one_source_cannot_take_the_whole_total() {
    let server = start(capped(3, 2)).await;
    let _first = admitted(&server).await;
    let second = admitted(&server).await;
    assert_refused(&server).await;
    // 另一個來源仍可使用剩下的全域額度。
    let mut other = connect_from(&server, "127.0.0.2").await;
    other.write_all(GET.as_bytes()).await.unwrap();
    assert!(read_response(&mut other).await.ends_with("ok"));
    // 拒絕沒有佔用額度：釋放一條就能再連一條。
    drop(second);
    let _third = admitted(&server).await;
}

#[tokio::test]
async fn trusted_proxies_skip_the_per_source_limit_but_not_the_total() {
    let server = start_with(test_app(), capped(4, 1), &["127.0.0.1"]).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(admitted(&server).await);
    }
    assert_refused(&server).await;
    held.truncate(3);
    held.push(admitted(&server).await);

    // 不在清單中的來源照常受限。
    held.truncate(1);
    let mut other = connect_from(&server, "127.0.0.2").await;
    other.write_all(GET.as_bytes()).await.unwrap();
    read_response(&mut other).await;
    let mut extra = connect_from(&server, "127.0.0.2").await;
    assert_eq!(read_to_close(&mut extra).await, "");
}

#[tokio::test]
async fn quota_returns_after_every_way_a_connection_can_end() {
    let server = start(Limits {
        max_connections: 1,
        max_connections_per_ip: 1,
        ..short()
    })
    .await;

    // 正常關閉。
    drop(admitted(&server).await);
    // 逾時：不送資料、標頭送一半、閒置。
    for sent in ["", "GET / HTTP/1.1\r\n", GET] {
        let mut stream = admitted(&server).await;
        stream.shutdown().await.unwrap();
        drop(stream);
        drop(admitted(&server).await);
        let mut stream = loop {
            let mut stream = connect(&server, sent).await;
            // 額度尚未歸還時會立刻關閉；重試直到這條連線被接受。
            let first = timeout(Duration::from_millis(100), stream.read(&mut [0; 1])).await;
            if !matches!(first, Ok(Ok(0) | Err(_))) {
                break stream;
            }
            sleep(Duration::from_millis(20)).await;
        };
        read_to_close(&mut stream).await;
        drop(admitted(&server).await);
    }
    // 錯誤：無法解析的請求、handler panic、送到一半就斷線。
    for sent in [
        "garbage\r\n\r\n",
        "GET /panic HTTP/1.1\r\nHost: localhost\r\n\r\n",
    ] {
        let mut stream = admitted(&server).await;
        stream.write_all(sent.as_bytes()).await.unwrap();
        read_to_close(&mut stream).await;
        drop(admitted(&server).await);
    }
    let mut stream = admitted(&server).await;
    stream.write_all(b"GET / HT").await.unwrap();
    drop(stream);
    drop(admitted(&server).await);
}

#[tokio::test]
async fn a_websocket_holds_its_quota_until_it_ends() {
    let server = start(Limits {
        max_connections: 1,
        max_connections_per_ip: 1,
        ..short()
    })
    .await;
    let url = format!("ws://{}/ws", server.address);
    // 由客戶端關閉、由伺服器結束、直接斷線。
    for ending in ["client", "server", "drop"] {
        let deadline = Instant::now() + PATIENCE;
        let mut socket = loop {
            match connect_async(&url).await {
                Ok((socket, _)) => break socket,
                Err(error) => assert!(Instant::now() < deadline, "{ending}: {error}"),
            }
            sleep(Duration::from_millis(20)).await;
        };
        sleep(LONGER).await;
        assert_refused(&server).await;
        match ending {
            "client" => {
                socket.close(None).await.unwrap();
                while timeout(PATIENCE, socket.next()).await.unwrap().is_some() {}
            }
            "server" => {
                socket.send(ClientMessage::text("bye")).await.unwrap();
                while timeout(PATIENCE, socket.next()).await.unwrap().is_some() {}
            }
            _ => {}
        }
        drop(socket);
        drop(admitted(&server).await);
    }
}

#[tokio::test]
async fn shutdown_finishes_requests_and_closes_idle_and_silent_connections() {
    let mut server = start(Limits {
        header_read_timeout: Duration::from_secs(60),
        ..short()
    })
    .await;
    let mut silent = connect(&server, "").await;
    let mut idle = connect(&server, GET).await;
    read_response(&mut idle).await;
    let mut busy = connect(&server, "GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
    let (mut socket, _) = connect_async(format!("ws://{}/ws", server.address))
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;

    server.shutdown.cancel();
    assert_eq!(read_to_close(&mut silent).await, "");
    assert_eq!(read_to_close(&mut idle).await, "");
    // 已停止 accept。
    let refused = async {
        match TcpStream::connect(server.address).await {
            Err(_) => true,
            Ok(mut stream) => read_to_close(&mut stream).await.is_empty(),
        }
    };
    assert!(refused.await);
    assert!(read_to_close(&mut busy).await.ends_with("done"));
    // 升級後的連線由自己的工作收尾，服務迴圈不等它。
    timeout(PATIENCE, &mut server.task).await.unwrap().unwrap();
    socket.send(ClientMessage::text("open")).await.unwrap();
    let reply = timeout(PATIENCE, socket.next()).await.unwrap();
    assert_eq!(reply.unwrap().unwrap().to_text().unwrap(), "open");
}

#[tokio::test]
async fn shutdown_with_an_unfinished_header_ends_at_the_header_timeout() {
    let mut server = start(short()).await;
    let mut half = connect(&server, "GET / HTTP/1.1\r\n").await;
    sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    server.shutdown.cancel();
    read_to_close(&mut half).await;
    timeout(PATIENCE, &mut server.task).await.unwrap().unwrap();
    assert!(started.elapsed() < SHORT * 4);
}
