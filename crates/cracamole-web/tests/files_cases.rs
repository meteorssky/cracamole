//! 檔案 API：分段上傳、下載 ticket、限制與中止。後端是經 `BackendLink::Memory`
//! 的假外掛；逾時案例用暫停的 tokio 時鐘，不實際等待。

use axum::{
    body::{to_bytes, Body, Bytes, HttpBody},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode},
    Router,
};
use cracamole_web::{
    media::MediaRegistry, router, BackendLink, WebConfig, WebRtcConfig, DEFAULT_MAX_FILE_BYTES,
};
use futures_util::{SinkExt, StreamExt};
use guac_protocol::Parser;
use guac_session::{
    BoxFuture, FileEntry, FileError, FileKind, FileRead, FileRequest, Listing, Params,
    ProtocolPlugin, SessionCtx, SessionError, WriteChunk,
};
use guacd::{
    config::LogLevel,
    logging::{init_web, recent_logs, LogEntry},
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const PASSWORD: &str = "correct-admin-password";
const ORIGIN: &str = "http://localhost";
const MIB: usize = 1024 * 1024;
const SOON: Duration = Duration::from_secs(10);

/// 假的遠端檔案系統；事件描述外掛實際看到的結果。
struct Remote {
    files: Mutex<HashMap<String, Vec<u8>>>,
    events: mpsc::UnboundedSender<String>,
    /// `/gated` 的提交要等這裡變成 `true`。
    gate: watch::Sender<bool>,
    sessions: AtomicUsize,
}

impl Remote {
    fn event(&self, text: impl Into<String>) {
        let _ = self.events.send(text.into());
    }

    fn entry(&self, path: &str) -> Result<FileEntry, FileError> {
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let (kind, size) = match path {
            "/dir" => (FileKind::Directory, None),
            "/short" | "/error" | "/hang" => (FileKind::File, Some(10)),
            "/long" | "/exact-then-error" | "/grown" => (FileKind::File, Some(4)),
            "/empty" | "/empty-error" => (FileKind::File, Some(0)),
            "/endless" => (FileKind::File, Some(1024 * 1024 * 1024)),
            _ => {
                let size = self.files.lock().unwrap().get(path).map(Vec::len);
                let size = size.ok_or(FileError::NotFound)?;
                (FileKind::File, Some(size as u64))
            }
        };
        Ok(FileEntry {
            name,
            kind,
            size,
            modified: Some(7),
            operable: true,
        })
    }

    async fn read(&self, path: String, reply: guac_session::FileReply<FileRead>) {
        let entry = match self.entry(&path) {
            Ok(entry) => entry,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let size = if path == "/grown" {
            Some(u64::MAX)
        } else {
            entry.size
        };
        let (tx, chunks) = mpsc::channel(1);
        let _ = reply.send(Ok(FileRead {
            name: entry.name,
            size,
            chunks,
        }));
        let send = |data: &'static [u8]| tx.send(Ok::<_, FileError>(Bytes::from_static(data)));
        match path.as_str() {
            "/short" => drop(send(b"abcd").await),
            "/error" | "/exact-then-error" => {
                let _ = send(b"abcd").await;
                let _ = tx.send(Err(FileError::Failed)).await;
            }
            "/empty-error" => drop(tx.send(Err(FileError::Failed)).await),
            "/empty" | "/grown" => {}
            "/long" => {
                let _ = send(b"abcd").await;
                let _ = send(b"efgh").await;
            }
            "/hang" => {
                let _ = send(b"abcd").await;
                tx.closed().await;
                self.event("read cancelled");
            }
            "/endless" => {
                let block = Bytes::from(vec![b'x'; 16 * 1024]);
                while tx.send(Ok(block.clone())).await.is_ok() {}
                self.event("read cancelled");
            }
            _ => {
                let data = self.files.lock().unwrap()[&path].clone();
                for piece in data.chunks(64 * 1024) {
                    if tx.send(Ok(Bytes::copy_from_slice(piece))).await.is_err() {
                        break;
                    }
                }
            }
        }
    }

    async fn write(
        &self,
        path: String,
        overwrite: bool,
        mut chunks: mpsc::Receiver<WriteChunk>,
        reply: guac_session::FileReply<u64>,
    ) {
        if path == "/deny" {
            drop(chunks);
            let _ = reply.send(Err(FileError::Forbidden));
            return;
        }
        if path == "/stall" {
            // 從不讀取；上傳端放棄時回覆端會被丟棄。
            let mut reply = reply;
            reply.closed().await;
            self.event("abort /stall");
            return;
        }
        let mut data = Vec::new();
        while let Some(chunk) = chunks.recv().await {
            match chunk {
                WriteChunk::Data(piece) => data.extend_from_slice(&piece),
                WriteChunk::Finish => {
                    self.event(format!("finish {path}"));
                    if path == "/gated" {
                        let _ = self.gate.subscribe().wait_for(|open| *open).await;
                    }
                    let written = data.len() as u64;
                    let exists = self.files.lock().unwrap().contains_key(&path);
                    if path == "/race" || (exists && !overwrite) {
                        let _ = reply.send(Err(FileError::Exists));
                        return;
                    }
                    self.files.lock().unwrap().insert(path.clone(), data);
                    self.event(format!("commit {path}"));
                    let _ = reply.send(Ok(written));
                    return;
                }
            }
        }
        self.event(format!("abort {path}"));
    }
}

struct FakeSsh(Arc<Remote>);

impl ProtocolPlugin for FakeSsh {
    fn name(&self) -> &'static str {
        "ssh"
    }
    fn arg_names(&self) -> &'static [&'static str] {
        &["hostname"]
    }
    fn handles_files(&self) -> bool {
        true
    }
    fn run(&self, mut ctx: SessionCtx, _params: Params) -> BoxFuture<Result<(), SessionError>> {
        let remote = self.0.clone();
        let number = remote.sessions.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let mut files = ctx.take_files().expect("file channel");
            loop {
                let request = tokio::select! {
                    _ = ctx.tx.cancelled() => break,
                    event = ctx.events.recv() => match event {
                        Some(_) => continue,
                        None => break,
                    },
                    request = files.recv() => match request {
                        Some(request) => request,
                        None => break,
                    },
                };
                let remote = remote.clone();
                tokio::spawn(async move {
                    match request {
                        FileRequest::List { path, reply, .. } => {
                            let _ = reply.send(Ok(Listing {
                                path: path.unwrap_or_else(|| format!("/home/{number}")),
                                entries: vec![remote.entry("/dir").unwrap()],
                                truncated: false,
                                can_upload: true,
                                can_download: true,
                            }));
                        }
                        FileRequest::Stat { path, reply, .. } => {
                            let _ = reply.send(remote.entry(&path));
                        }
                        FileRequest::Read { path, reply, .. } => remote.read(path, reply).await,
                        FileRequest::Write {
                            path,
                            overwrite,
                            chunks,
                            reply,
                            ..
                        } => remote.write(path, overwrite, chunks, reply).await,
                    }
                });
            }
            Ok(())
        })
    }
}

/// 不支援檔案的協定：通道在工作階段開始時就關閉。
struct PlainTelnet;

impl ProtocolPlugin for PlainTelnet {
    fn name(&self) -> &'static str {
        "telnet"
    }
    fn arg_names(&self) -> &'static [&'static str] {
        &["hostname"]
    }
    fn run(&self, mut ctx: SessionCtx, _params: Params) -> BoxFuture<Result<(), SessionError>> {
        Box::pin(async move {
            while ctx.events.recv().await.is_some() {}
            Ok(())
        })
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Tunnel {
    socket: Socket,
    /// 已做 URL 編碼。
    sid: String,
    /// 連線庫的 id；log 以它區分同時進行的案例。
    connection: String,
}

/// 這條連線寫過的 log。
fn lines(connection: &str) -> Vec<LogEntry> {
    recent_logs(None, None)
        .into_iter()
        .filter(|entry| entry.connection.as_deref() == Some(connection))
        .collect()
}

/// 等到這條連線寫出含 `text` 的一行。不用 tokio 計時器：有些案例暫停了時鐘。
async fn logged(connection: &str, text: &str) -> LogEntry {
    let deadline = std::time::Instant::now() + SOON;
    loop {
        if let Some(entry) = lines(connection)
            .into_iter()
            .find(|entry| entry.message.contains(text))
        {
            return entry;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no {text:?} in {:#?}",
            lines(connection)
        );
        tokio::task::yield_now().await;
    }
}

struct Env {
    app: Router,
    cookie: String,
    remote: Arc<Remote>,
    events: mpsc::UnboundedReceiver<String>,
    address: SocketAddr,
    shutdown: CancellationToken,
    server: tokio::task::JoinHandle<()>,
    _directory: tempfile::TempDir,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
}

async fn env() -> Env {
    env_with_limit(DEFAULT_MAX_FILE_BYTES).await
}

async fn env_with_limit(max_file_bytes: u64) -> Env {
    static LOGGING: std::sync::Once = std::sync::Once::new();
    LOGGING.call_once(|| init_web(LogLevel::Info));
    let directory = tempfile::tempdir().unwrap();
    let shutdown = CancellationToken::new();
    let (events_tx, events) = mpsc::unbounded_channel();
    let remote = Arc::new(Remote {
        files: Mutex::new(HashMap::from([
            ("/a".to_string(), b"hello".to_vec()),
            ("/big".to_string(), vec![7; 3 * MIB]),
        ])),
        events: events_tx,
        gate: watch::Sender::new(false),
        sessions: AtomicUsize::new(0),
    });
    let (daemon, incoming) = mpsc::channel(8);
    tokio::spawn(guacd::serve_streams(
        incoming,
        Arc::new(
            guacd::Registry::new()
                .with(FakeSsh(remote.clone()))
                .with(PlainTelnet),
        ),
        guacd::ServerConfig::default(),
        shutdown.clone(),
    ));
    let app = router(WebConfig {
        username: "admin".into(),
        password: PASSWORD.into(),
        data_dir: directory.path().into(),
        secure_cookie: false,
        trusted_proxies: Vec::new(),
        allowed_hosts: Vec::new(),
        backend: BackendLink::Memory(daemon),
        shutdown: shutdown.clone(),
        media_registry: Arc::new(MediaRegistry::default()),
        webrtc: WebRtcConfig {
            enabled: false,
            turn: None,
        },
        max_file_bytes,
    })
    .await
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = app
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    let stop = shutdown.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, service)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await
            .unwrap();
    });
    let mut env = Env {
        app,
        cookie: String::new(),
        remote,
        events,
        address,
        shutdown,
        server,
        _directory: directory,
    };
    env.cookie = env.login().await;
    env
}

fn builder(method: &str, path: &str, cookie: &str, origin: &str) -> axum::http::request::Builder {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost")
        .extension(ConnectInfo(
            "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
        ));
    if !origin.is_empty() {
        request = request.header("origin", origin);
    }
    if !cookie.is_empty() {
        request = request.header("cookie", cookie);
    }
    request
}

async fn reply(app: Router, request: Request<Body>) -> Reply {
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 8 * MIB).await.unwrap();
    Reply {
        status,
        headers,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

fn files_url(sid: &str, tail: &str) -> String {
    format!("/api/sessions/{sid}/files/{tail}")
}

impl Env {
    async fn login(&self) -> String {
        let request = builder("POST", "/api/login", "", ORIGIN)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"username":"admin","password":PASSWORD}).to_string(),
            ))
            .unwrap();
        let answer = reply(self.app.clone(), request).await;
        assert_eq!(answer.status, StatusCode::OK);
        let cookie = answer.headers["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn tunnel(&self, protocol: &str) -> Tunnel {
        let request = builder("POST", "/api/connections", &self.cookie, ORIGIN)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"name":"n","protocol":protocol,"params":{"hostname":"h"}}).to_string(),
            ))
            .unwrap();
        let created = reply(self.app.clone(), request).await;
        assert_eq!(created.status, StatusCode::CREATED);
        let id = created.json["id"].as_str().unwrap();
        let mut request = format!("ws://{}/api/connections/{id}/tunnel", self.address)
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
        let first = parser.next_instruction().unwrap();
        assert_eq!(first.opcode, "");
        Tunnel {
            socket,
            sid: first.args[0].replace('$', "%24"),
            connection: id.to_owned(),
        }
    }

    async fn json(&self, path: &str, body: Value) -> Reply {
        let request = builder("POST", path, &self.cookie, ORIGIN)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        reply(self.app.clone(), request).await
    }

    /// status／complete／abort：沒有 body，也沒有 Content-Type。
    async fn empty(&self, path: &str) -> Reply {
        let request = builder("POST", path, &self.cookie, ORIGIN)
            .body(Body::empty())
            .unwrap();
        reply(self.app.clone(), request).await
    }

    fn chunk_request(&self, sid: &str, id: &str, offset: u64, body: Body) -> Request<Body> {
        builder(
            "POST",
            &files_url(sid, &format!("uploads/{id}/chunk")),
            &self.cookie,
            ORIGIN,
        )
        .header("content-type", "application/octet-stream")
        .header("x-cracamole-offset", offset.to_string())
        .body(body)
        .unwrap()
    }

    async fn chunk(&self, sid: &str, id: &str, offset: u64, data: impl Into<Body>) -> Reply {
        let request = self.chunk_request(sid, id, offset, data.into());
        reply(self.app.clone(), request).await
    }

    async fn upload_call(&self, sid: &str, id: &str, action: &str) -> Reply {
        self.empty(&files_url(sid, &format!("uploads/{id}/{action}")))
            .await
    }

    async fn create(&self, sid: &str, path: &str, size: u64, overwrite: bool) -> Reply {
        self.json(
            &files_url(sid, "uploads"),
            json!({"path":path,"size":size,"overwrite":overwrite}),
        )
        .await
    }

    async fn upload(&self, sid: &str, path: &str, size: u64) -> String {
        let answer = self.create(sid, path, size, false).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.json);
        assert_eq!(answer.json["chunk_size"], MIB);
        answer.json["upload_id"].as_str().unwrap().to_owned()
    }

    async fn ticket(&self, sid: &str, path: &str) -> String {
        let answer = self
            .json(&files_url(sid, "ticket"), json!({ "path": path }))
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.json);
        answer.json["ticket"].as_str().unwrap().to_owned()
    }

    async fn get(&self, ticket: &str) -> axum::response::Response {
        let request = builder("GET", &format!("/api/downloads/{ticket}"), &self.cookie, "")
            .body(Body::empty())
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn download(&self, sid: &str, path: &str) -> axum::response::Response {
        let ticket = self.ticket(sid, path).await;
        self.get(&ticket).await
    }

    async fn event(&mut self, expected: &str) {
        loop {
            let event = tokio::time::timeout(SOON, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("no event {expected}"))
                .expect("events");
            if event == expected {
                return;
            }
        }
    }

    /// 目前已發生、尚未讀取的事件。
    fn pending_events(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }
}

/// 讀完剩餘的回應內容；`Err` 代表傳輸以錯誤終止。
async fn drain(body: Body) -> Result<usize, ()> {
    let mut stream = body.into_data_stream();
    let mut total = 0;
    while let Some(piece) = tokio::time::timeout(SOON, stream.next())
        .await
        .expect("body hangs")
    {
        total += piece.map_err(drop)?.len();
    }
    Ok(total)
}

/// 每隔 `every` 送一段資料的上傳內容；`then_hang` 時送完後永遠不結束。
fn slow_body(pieces: usize, every: Duration, then_hang: bool) -> Body {
    Body::from_stream(futures_util::stream::unfold(0, move |sent| async move {
        if sent == pieces {
            if then_hang {
                std::future::pending::<()>().await;
            }
            return None;
        }
        tokio::time::sleep(every).await;
        Some((Ok::<_, std::io::Error>(Bytes::from_static(b"z")), sent + 1))
    }))
}

#[tokio::test]
async fn files_requires_login_same_origin_and_a_known_session() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let id = env.upload(sid, "/new", 1).await;
    let posts = [
        files_url(sid, "list"),
        files_url(sid, "ticket"),
        files_url(sid, "uploads"),
        files_url(sid, &format!("uploads/{id}/chunk")),
        files_url(sid, &format!("uploads/{id}/status")),
        files_url(sid, &format!("uploads/{id}/complete")),
        files_url(sid, &format!("uploads/{id}/abort")),
    ];
    for path in &posts {
        for (cookie, origin, expected) in [
            ("", ORIGIN, StatusCode::UNAUTHORIZED),
            (
                env.cookie.as_str(),
                "http://evil.invalid",
                StatusCode::FORBIDDEN,
            ),
            (env.cookie.as_str(), "", StatusCode::FORBIDDEN),
        ] {
            let request = builder("POST", path, cookie, origin)
                .header("content-type", "application/json")
                .header("x-cracamole-offset", "0")
                .body(Body::from("{}"))
                .unwrap();
            let answer = reply(env.app.clone(), request).await;
            assert_eq!(answer.status, expected, "{path}");
            assert!(answer.json["error"].is_string(), "our errors are JSON");
        }
    }
    let ticket = env.ticket(sid, "/a").await;
    let request = builder("GET", &format!("/api/downloads/{ticket}"), "", "")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        reply(env.app.clone(), request).await.status,
        StatusCode::UNAUTHORIZED
    );
    // GET 下載不需 Origin；未登入的嘗試也沒有用掉 ticket。
    assert_eq!(env.get(&ticket).await.status(), StatusCode::OK);

    let unknown = "%2400000000-0000-0000-0000-000000000000";
    for answer in [
        env.json(&files_url(unknown, "list"), json!({"path":null}))
            .await,
        env.json(&files_url(unknown, "ticket"), json!({"path":"/a"}))
            .await,
        env.create(unknown, "/x", 1, false).await,
        env.upload_call(unknown, &id, "status").await,
        env.upload_call(unknown, &id, "complete").await,
        env.upload_call(unknown, &id, "abort").await,
        env.chunk(unknown, &id, 0, "a").await,
    ] {
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
    }
    // 以上都沒有動到原本的上傳。
    let status = env.upload_call(sid, &id, "status").await;
    assert_eq!(status.json, json!({"received":0}));
}

#[tokio::test]
async fn files_are_unavailable_without_a_file_channel() {
    let env = env().await;
    let tunnel = env.tunnel("telnet").await;
    let sid = &tunnel.sid;
    for answer in [
        env.json(&files_url(sid, "list"), json!({"path":null}))
            .await,
        env.json(&files_url(sid, "ticket"), json!({"path":"/a"}))
            .await,
        env.create(sid, "/x", 1, false).await,
    ] {
        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    }
}

#[tokio::test]
async fn files_of_two_tunnels_do_not_interfere() {
    let env = env().await;
    let mut first = env.tunnel("ssh").await;
    let second = env.tunnel("ssh").await;
    assert_ne!(first.sid, second.sid);
    let list = |sid: String| {
        let env = &env;
        async move {
            env.json(&files_url(&sid, "list"), json!({"path":null}))
                .await
        }
    };
    let a = list(first.sid.clone()).await;
    let b = list(second.sid.clone()).await;
    assert_eq!(
        (a.status, b.status),
        (StatusCode::OK, StatusCode::OK),
        "{}",
        a.json
    );
    assert_ne!(a.json["path"], b.json["path"]);
    assert_eq!(
        a.json["entries"][0],
        json!({"name":"dir","kind":"directory","size":null,"modified":7,"operable":true})
    );
    assert_eq!(a.json["can_upload"], true);
    assert_eq!(a.json["can_download"], true);
    assert_eq!(a.json["truncated"], false);

    let mine = env.upload(&first.sid, "/one", 2).await;
    let theirs = env.upload(&second.sid, "/two", 2).await;
    // upload id 不能跨工作階段使用。
    assert_eq!(
        env.chunk(&second.sid, &mine, 0, "no").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        env.upload_call(&second.sid, &mine, "abort").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(env.chunk(&first.sid, &mine, 0, "ok").await.status, 200);

    first.socket.close(None).await.unwrap();
    while first.socket.next().await.is_some() {}
    wait_gone(&env, &first.sid).await;
    assert_eq!(list(second.sid.clone()).await.status, StatusCode::OK);
    assert_eq!(env.chunk(&second.sid, &theirs, 0, "ok").await.status, 200);
    let done = env.upload_call(&second.sid, &theirs, "complete").await;
    assert_eq!(done.status, StatusCode::CREATED);
}

async fn wait_gone(env: &Env, sid: &str) {
    tokio::time::timeout(SOON, async {
        while env
            .json(&files_url(sid, "list"), json!({"path":null}))
            .await
            .status
            != StatusCode::NOT_FOUND
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("session still registered");
}

#[tokio::test]
async fn files_chunked_upload_resend_ahead_and_repeated_complete() {
    let mut env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let size = MIB as u64 + 3;
    let id = env.upload(sid, "/new", size).await;

    let answer = env.chunk(sid, &id, 0, vec![1; MIB]).await;
    assert_eq!(answer.json, json!({"received": MIB}));
    // 重送：不重寫，直接回目前 received。
    let answer = env.chunk(sid, &id, 0, vec![9; MIB]).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json, json!({"received": MIB}));
    let ahead = env.chunk(sid, &id, size, "x").await;
    assert_eq!(ahead.status, StatusCode::CONFLICT);
    assert_eq!(ahead.json["received"], MIB);
    assert!(ahead.json["error"].is_string());

    let early = env.upload_call(sid, &id, "complete").await;
    assert_eq!(early.status, StatusCode::CONFLICT);
    assert_eq!(early.json["received"], MIB);

    let over = env.chunk(sid, &id, MIB as u64, "abcd").await;
    assert_eq!(over.status, StatusCode::BAD_REQUEST, "beyond declared size");
    assert_eq!(env.chunk(sid, &id, MIB as u64, "abc").await.status, 200);
    let status = env.upload_call(sid, &id, "status").await;
    assert_eq!(status.json, json!({ "received": size }));

    for _ in 0..2 {
        let done = env.upload_call(sid, &id, "complete").await;
        assert_eq!(done.status, StatusCode::CREATED, "{}", done.json);
        assert_eq!(done.json, json!({ "size": size }));
    }
    let stored = env.remote.files.lock().unwrap()["/new"].clone();
    assert_eq!(stored.len() as u64, size);
    assert!(stored[..MIB].iter().all(|&b| b == 1));
    assert_eq!(&stored[MIB..], b"abc");
    let commits = env.pending_events();
    assert_eq!(commits.iter().filter(|e| *e == "commit /new").count(), 1);
    // 完成後重送舊塊、abort 都無副作用。
    assert_eq!(env.chunk(sid, &id, 0, "zz").await.json["received"], size);
}

#[tokio::test]
async fn files_concurrent_chunks_at_one_offset_are_written_once() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let id = env.upload(sid, "/new", 8).await;
    let (a, b, c) = tokio::join!(
        env.chunk(sid, &id, 0, "abcd"),
        env.chunk(sid, &id, 0, "abcd"),
        env.chunk(sid, &id, 0, "abcd"),
    );
    for answer in [a, b, c] {
        assert_eq!(answer.json, json!({"received":4}));
    }
    assert_eq!(env.chunk(sid, &id, 4, "efgh").await.status, 200);
    assert_eq!(env.upload_call(sid, &id, "complete").await.status, 201);
    assert_eq!(env.remote.files.lock().unwrap()["/new"], b"abcdefgh");
}

#[tokio::test]
async fn files_chunk_and_file_size_limits_apply_to_declared_and_actual_bytes() {
    let env = env_with_limit(2 * MIB as u64).await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let over = env.create(sid, "/new", 2 * MIB as u64 + 1, false).await;
    assert_eq!(over.status, StatusCode::PAYLOAD_TOO_LARGE);
    let id = env.upload(sid, "/new", 2 * MIB as u64).await;

    let answer = env.chunk(sid, &id, 0, vec![0; MIB + 1]).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(answer.json["error"].is_string());
    // 沒有 Content-Length 時以實際收到的 bytes 判斷。
    let pieces = [vec![0u8; MIB], vec![0u8; 1]].map(Ok::<_, std::io::Error>);
    let streamed = Body::from_stream(futures_util::stream::iter(pieces));
    let answer = env.chunk(sid, &id, 0, streamed).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    let declared = builder(
        "POST",
        &files_url(sid, &format!("uploads/{id}/chunk")),
        &env.cookie,
        ORIGIN,
    )
    .header("x-cracamole-offset", "0")
    .header("content-length", (MIB + 1).to_string())
    .body(Body::empty())
    .unwrap();
    assert_eq!(
        reply(env.app.clone(), declared).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        env.upload_call(sid, &id, "status").await.json,
        json!({"received":0})
    );
    for offset in ["", "-1", "+1", "x"] {
        let mut request = env.chunk_request(sid, &id, 0, Body::from("a"));
        request
            .headers_mut()
            .insert("x-cracamole-offset", offset.parse().unwrap());
        assert_eq!(
            reply(env.app.clone(), request).await.status,
            StatusCode::BAD_REQUEST,
            "{offset:?}"
        );
    }

    // 下載：Stat 與開檔回報的大小都受限。
    let big = env
        .json(&files_url(sid, "ticket"), json!({"path":"/big"}))
        .await;
    assert_eq!(big.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        env.download(sid, "/grown").await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn files_empty_upload_completes_without_chunks() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let id = env.upload(&tunnel.sid, "/new", 0).await;
    let done = env.upload_call(&tunnel.sid, &id, "complete").await;
    assert_eq!(done.status, StatusCode::CREATED);
    assert_eq!(done.json, json!({"size":0}));
    assert!(env.remote.files.lock().unwrap()["/new"].is_empty());
}

#[tokio::test]
async fn files_existing_names_conflict_at_create_and_at_commit() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let early = env.create(sid, "/a", 1, false).await;
    assert_eq!(early.status, StatusCode::CONFLICT);
    assert!(early.json.get("received").is_none());
    assert!(early.json.get("directory").is_none());
    // 資料夾無論是否要求覆寫，都明確標示，前端不得再詢問覆寫。
    for overwrite in [false, true] {
        let folder = env.create(sid, "/dir", 1, overwrite).await;
        assert_eq!(folder.status, StatusCode::CONFLICT);
        assert_eq!(folder.json["directory"], true);
        assert!(folder.json["error"].is_string());
    }
    assert_eq!(env.create(sid, "/a", 1, true).await.status, 201);

    // 建立時不存在、提交時出現。
    let id = env.upload(sid, "/race", 1).await;
    assert_eq!(env.chunk(sid, &id, 0, "x").await.status, 200);
    for _ in 0..2 {
        let done = env.upload_call(sid, &id, "complete").await;
        assert_eq!(done.status, StatusCode::CONFLICT);
        assert!(done.json["error"].is_string());
        assert!(done.json.get("received").is_none());
    }
    for path in ["", "/a\0b"] {
        assert_eq!(
            env.create(sid, path, 1, false).await.status,
            StatusCode::BAD_REQUEST
        );
    }
    for path in ["/dir", ""] {
        let answer = env
            .json(&files_url(sid, "ticket"), json!({ "path": path }))
            .await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    }
    let missing = env
        .json(&files_url(sid, "ticket"), json!({"path":"/nope"}))
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn files_remote_refusal_is_reported_on_the_next_chunk() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let id = env.upload(sid, "/deny", 4).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let answer = env.chunk(sid, &id, 0, "abcd").await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert!(answer.json["error"].is_string());
    assert_eq!(env.upload_call(sid, &id, "status").await.status, 403);
}

#[tokio::test]
async fn files_commit_survives_a_disconnected_client() {
    let mut env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let id = env.upload(sid, "/gated", 2).await;
    assert_eq!(env.chunk(sid, &id, 0, "ok").await.status, 200);
    let request = builder(
        "POST",
        &files_url(sid, &format!("uploads/{id}/complete")),
        &env.cookie,
        ORIGIN,
    )
    .body(Body::empty())
    .unwrap();
    let client = tokio::spawn(reply(env.app.clone(), request));
    env.event("finish /gated").await;
    client.abort();
    assert!(client.await.is_err(), "the request was dropped mid-commit");
    // 提交中的 abort 不撤回。
    assert_eq!(env.upload_call(sid, &id, "abort").await.status, 204);
    env.remote.gate.send_replace(true);
    env.event("commit /gated").await;
    let done = env.upload_call(sid, &id, "complete").await;
    assert_eq!(done.status, StatusCode::CREATED, "{}", done.json);
    assert_eq!(done.json, json!({"size":2}));
    assert!(!env.pending_events().contains(&"commit /gated".to_string()));
}

#[tokio::test]
async fn files_abort_is_repeatable_and_discards_the_upload() {
    let mut env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let id = env.upload(sid, "/new", 4).await;
    assert_eq!(env.chunk(sid, &id, 0, "ab").await.status, 200);
    for _ in 0..2 {
        assert_eq!(env.upload_call(sid, &id, "abort").await.status, 204);
    }
    env.event("abort /new").await;
    assert_eq!(env.upload_call(sid, &id, "status").await.status, 404);
    assert!(!env.remote.files.lock().unwrap().contains_key("/new"));
    let line = logged(&tunnel.connection, "upload aborted: ").await;
    assert_eq!(line.level, "INFO");
    assert!(
        line.message
            .starts_with("upload aborted: reason=user-cancelled bytes=2/4 duration_ms="),
        "{}",
        line.message
    );
}

#[tokio::test]
async fn files_idle_uploads_are_aborted_but_slow_ones_are_not() {
    let mut env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = tunnel.sid.clone();
    let idle = env.upload(&sid, "/idle", 4).await;
    let slow = env.upload(&sid, "/slow", 5).await;
    tokio::time::pause();

    // 一塊花了 250 秒，但每 50 秒都有資料，不算閒置。
    let answer = env
        .chunk(&sid, &slow, 0, slow_body(5, Duration::from_secs(50), false))
        .await;
    assert_eq!(answer.json, json!({"received":5}), "{}", answer.status);
    // 同一段時間裡沒有任何資料的上傳已被中止。
    assert_eq!(env.upload_call(&sid, &idle, "status").await.status, 404);
    env.event("abort /idle").await;

    let done = env.upload_call(&sid, &slow, "complete").await;
    assert_eq!(done.status, StatusCode::CREATED);
    // 結果保留 60 秒。
    tokio::time::sleep(Duration::from_secs(59)).await;
    assert_eq!(
        env.upload_call(&sid, &slow, "complete").await.status,
        StatusCode::CREATED
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(env.upload_call(&sid, &slow, "complete").await.status, 404);

    let kept = env.upload(&sid, "/kept", 4).await;
    tokio::time::sleep(Duration::from_secs(59)).await;
    assert_eq!(env.upload_call(&sid, &kept, "status").await.status, 200);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(env.upload_call(&sid, &kept, "status").await.status, 404);
    logged(&tunnel.connection, "upload completed: bytes=5").await;
    let idle: Vec<_> = lines(&tunnel.connection)
        .into_iter()
        .filter(|line| line.message.starts_with("upload aborted: reason=idle"))
        .collect();
    assert_eq!(idle.len(), 2, "{idle:?}");
    assert!(idle.iter().all(|line| line.level == "INFO"));
}

#[tokio::test]
async fn files_stalled_and_trickling_chunks_are_bounded() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = tunnel.sid.clone();
    let stalled = env.upload(&sid, "/stalled", 100).await;
    tokio::time::pause();
    let answer = env
        .chunk(
            &sid,
            &stalled,
            0,
            slow_body(1, Duration::from_secs(1), true),
        )
        .await;
    assert!(
        matches!(answer.status.as_u16(), 404 | 504),
        "{}",
        answer.status
    );

    // 每 50 秒 1 byte：永遠不閒置，但 600 秒內沒有完成任何一塊就中止。
    let trickle = env.upload(&sid, "/trickle", 100).await;
    let started = tokio::time::Instant::now();
    let answer = env
        .chunk(
            &sid,
            &trickle,
            0,
            slow_body(10_000, Duration::from_secs(50), false),
        )
        .await;
    assert!(
        matches!(answer.status.as_u16(), 404 | 504),
        "{}",
        answer.status
    );
    assert!(started.elapsed() <= Duration::from_secs(601));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(env.upload_call(&sid, &trickle, "status").await.status, 404);
}

#[tokio::test]
async fn files_forwarding_to_a_stalled_remote_times_out_without_counting() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = tunnel.sid.clone();
    let id = env.upload(&sid, "/stall", 8).await;
    // 通道容量 1：第一塊排入，第二塊等遠端。
    assert_eq!(env.chunk(&sid, &id, 0, "ab").await.status, 200);
    tokio::time::pause();
    let answer = env.chunk(&sid, &id, 2, "cd").await;
    assert_eq!(answer.status, StatusCode::GATEWAY_TIMEOUT);
    let status = env.upload_call(&sid, &id, "status").await;
    assert_eq!(status.json, json!({"received":2}));
    let line = logged(&tunnel.connection, "step=forward").await;
    assert_eq!(line.level, "WARNING");
    assert_eq!(
        line.message,
        "upload failed: step=forward error=timeout sftp=-"
    );
    let warnings = lines(&tunnel.connection)
        .into_iter()
        .filter(|line| line.level == "WARNING")
        .count();
    assert_eq!(warnings, 1, "one failure, one line");
}

#[tokio::test]
async fn files_download_sends_a_one_time_attachment() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = &tunnel.sid;
    let name = "/報告 \"v1\"\r\n.txt";
    env.remote
        .files
        .lock()
        .unwrap()
        .insert(name.into(), b"content".to_vec());
    let answer = env
        .json(&files_url(sid, "ticket"), json!({ "path": name }))
        .await;
    assert_eq!(answer.json["size"], 7);
    assert_eq!(answer.json["name"], name.trim_start_matches('/'));
    let ticket = answer.json["ticket"].as_str().unwrap().to_owned();
    assert_eq!(ticket.len(), 64, "256 bits");
    assert_ne!(ticket, env.ticket(sid, name).await);

    // HEAD 不得用掉 ticket。
    let head = builder("HEAD", &format!("/api/downloads/{ticket}"), &env.cookie, "")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        reply(env.app.clone(), head).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );

    let response = env.get(&ticket).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["content-length"], "7");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=\"__ _v1_.txt\"; \
         filename*=UTF-8''%E5%A0%B1%E5%91%8A%20%22v1%22.txt"
    );
    assert_eq!(drain(response.into_body()).await, Ok(7));
    assert_eq!(env.get(&ticket).await.status(), StatusCode::NOT_FOUND);

    let big = env.download(sid, "/big").await;
    assert_eq!(drain(big.into_body()).await, Ok(3 * MIB));
    let empty = env.download(sid, "/empty").await;
    assert_eq!(empty.headers()["content-length"], "0");
    assert_eq!(drain(empty.into_body()).await, Ok(0));
    assert_eq!(
        env.download(sid, "/empty-error").await.status(),
        StatusCode::BAD_GATEWAY
    );

    let expiring = env.ticket(sid, "/a").await;
    let fresh = env.ticket(sid, "/a").await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(59)).await;
    assert_eq!(env.get(&fresh).await.status(), StatusCode::OK);
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(env.get(&expiring).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn files_download_that_does_not_match_its_length_ends_in_an_error() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    for path in ["/short", "/error", "/long", "/exact-then-error"] {
        let response = env.download(&tunnel.sid, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let declared: usize = response.headers()["content-length"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(!response.body().is_end_stream());
        assert_eq!(drain(response.into_body()).await, Err(()), "{path}");
        assert!(declared >= 4);

        // 真正的 HTTP 用戶端：收到的 bytes 少於 Content-Length。
        let ticket = env.ticket(&tunnel.sid, path).await;
        let (length, received) = raw_download(&env, &ticket).await.finish().await;
        assert!(received < length, "{path}: {received} of {length}");
    }
}

struct RawDownload {
    stream: TcpStream,
    length: usize,
    received: usize,
}

impl RawDownload {
    /// 讀到伺服器關閉連線；回傳（宣告長度, 實收長度）。
    async fn finish(mut self) -> (usize, usize) {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let read = tokio::time::timeout(SOON, self.stream.read(&mut buffer))
                .await
                .expect("connection stays open");
            match read {
                Ok(0) | Err(_) => return (self.length, self.received),
                Ok(n) => self.received += n,
            }
            assert!(self.received < self.length, "body looks complete");
        }
    }
}

/// 以原始 TCP 開始下載，讀到回應標頭為止。
async fn raw_download(env: &Env, ticket: &str) -> RawDownload {
    let mut stream = TcpStream::connect(env.address).await.unwrap();
    let request = format!(
        "GET /api/downloads/{ticket} HTTP/1.1\r\nHost: localhost\r\nCookie: {}\r\n\r\n",
        env.cookie
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let end = loop {
        let mut buffer = [0; 1024];
        let read = tokio::time::timeout(SOON, stream.read(&mut buffer))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(read, 0, "no response header");
        head.extend_from_slice(&buffer[..read]);
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let text = String::from_utf8_lossy(&head[..end]).to_ascii_lowercase();
    assert!(text.starts_with("http/1.1 200"), "{text}");
    let length = text
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    RawDownload {
        stream,
        length,
        received: head.len() - end,
    }
}

#[tokio::test]
async fn files_each_session_allows_four_transfers() {
    let mut env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = tunnel.sid.clone();
    let mut downloads = Vec::new();
    for _ in 0..2 {
        downloads.push(env.download(&sid, "/endless").await);
    }
    let first = env.upload(&sid, "/one", 1).await;
    env.upload(&sid, "/two", 1).await;
    assert_eq!(env.create(&sid, "/three", 1, false).await.status, 429);
    assert_eq!(env.download(&sid, "/a").await.status(), 429);

    // 放棄上傳、客戶端丟棄下載都會釋放名額。
    env.upload_call(&sid, &first, "abort").await;
    env.upload(&sid, "/three", 1).await;
    drop(downloads.pop());
    env.event("read cancelled").await;
    assert_eq!(env.create(&sid, "/four", 1, false).await.status, 201);

    // 其他工作階段有自己的名額。
    let other = env.tunnel("ssh").await;
    env.upload(&other.sid, "/five", 1).await;
}

#[tokio::test]
async fn files_unfinished_uploads_and_tickets_are_limited_globally() {
    let env = env().await;
    let mut tunnels = Vec::new();
    for number in 0..5 {
        tunnels.push(env.tunnel("ssh").await);
        if number < 4 {
            for file in 0..4 {
                env.upload(&tunnels[number].sid, &format!("/{number}-{file}"), 1)
                    .await;
            }
        }
    }
    assert_eq!(
        env.create(&tunnels[4].sid, "/over", 1, false).await.status,
        429
    );
    let sid = &tunnels[4].sid;
    for _ in 0..64 {
        env.ticket(sid, "/a").await;
    }
    let over = env
        .json(&files_url(sid, "ticket"), json!({"path":"/a"}))
        .await;
    assert_eq!(over.status, StatusCode::TOO_MANY_REQUESTS);
}

#[derive(Clone, Copy, Debug)]
enum End {
    Logout,
    Expiry,
    Shutdown,
    TunnelClose,
}

/// 上傳與下載進行中發生 `end`：兩者都立即中止，外掛看得到通道被丟棄。
async fn transfers_stop_on(end: End) {
    let mut env = env().await;
    let mut tunnel = env.tunnel("ssh").await;
    let sid = tunnel.sid.clone();
    let id = env.upload(&sid, "/new", 8).await;
    assert_eq!(env.chunk(&sid, &id, 0, "ab").await.status, 200);
    let stuck = env.upload(&sid, "/stall", 8).await;
    assert_eq!(env.chunk(&sid, &stuck, 0, "ab").await.status, 200);
    // 一個下載從不讀取，另一個正在等資料。
    let unread = env.download(&sid, "/endless").await;
    let waiting = env.download(&sid, "/hang").await;
    // 不在讀取端設計時器：快轉 8 小時會連它一起到期。
    let waiting = tokio::spawn(to_bytes(waiting.into_body(), MIB));
    // 轉送中與接收中的 chunk 請求。
    let blocked = tokio::spawn(reply(
        env.app.clone(),
        env.chunk_request(&sid, &stuck, 2, Body::from("cd")),
    ));
    let receiving = tokio::spawn(reply(
        env.app.clone(),
        env.chunk_request(&sid, &id, 2, slow_body(1, Duration::from_millis(1), true)),
    ));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!blocked.is_finished() && !receiving.is_finished() && !waiting.is_finished());

    match end {
        End::Logout => {
            assert_eq!(env.empty("/api/logout").await.status, 204);
        }
        End::Expiry => {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(8 * 3600 + 1)).await;
        }
        End::Shutdown => env.shutdown.cancel(),
        End::TunnelClose => {
            tunnel.socket.close(None).await.unwrap();
            while tunnel.socket.next().await.is_some() {}
        }
    }

    let waiting = tokio::time::timeout(SOON, waiting).await.unwrap();
    assert!(waiting.unwrap().is_err(), "{end:?}");
    assert_eq!(drain(unread.into_body()).await, Err(()), "{end:?}");
    for task in [blocked, receiving] {
        let answer = tokio::time::timeout(SOON, task).await.unwrap().unwrap();
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{end:?}");
    }
    let mut expected = vec![
        "abort /new",
        "abort /stall",
        "read cancelled",
        "read cancelled",
    ];
    while !expected.is_empty() {
        let event = tokio::time::timeout(SOON, env.events.recv())
            .await
            .unwrap_or_else(|_| panic!("{end:?}: missing {expected:?}"))
            .unwrap();
        if let Some(at) = expected.iter().position(|e| *e == event) {
            expected.remove(at);
        }
    }
    assert!(!env.remote.files.lock().unwrap().contains_key("/new"));

    let (transfer, close) = match end {
        End::Logout => ("logout", "logout"),
        End::Expiry => ("login-expired", "login-expired"),
        End::Shutdown => ("shutdown", "shutdown"),
        End::TunnelClose => ("session-ended", "browser-"),
    };
    // 尾端的 close 交握有 1 秒上限；時鐘停著就永遠等不到。
    if matches!(end, End::Expiry) {
        tokio::time::resume();
    }
    for operation in ["upload", "download"] {
        let line = logged(&tunnel.connection, &format!("{operation} aborted: ")).await;
        assert!(
            line.message.contains(&format!("reason={transfer} ")),
            "{end:?}: {}",
            line.message
        );
        assert_eq!(line.level, "INFO");
    }
    let line = logged(&tunnel.connection, "web tunnel closed: ").await;
    assert!(
        line.message.contains(&format!("reason={close}")),
        "{end:?}: {}",
        line.message
    );
}

#[tokio::test]
async fn files_logout_stops_transfers() {
    transfers_stop_on(End::Logout).await;
}

#[tokio::test]
async fn files_session_expiry_stops_transfers() {
    transfers_stop_on(End::Expiry).await;
}

#[tokio::test]
async fn files_server_shutdown_stops_transfers() {
    transfers_stop_on(End::Shutdown).await;
}

#[tokio::test]
async fn files_tunnel_close_stops_transfers() {
    transfers_stop_on(End::TunnelClose).await;
}

#[tokio::test]
async fn files_logout_of_the_requesting_login_stops_its_download() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    // 第二個登入在第一個登入開的 tunnel 上下載。
    let second = env.login().await;
    let ticket = env.ticket(&tunnel.sid, "/hang").await;
    let request = builder("GET", &format!("/api/downloads/{ticket}"), &second, "")
        .body(Body::empty())
        .unwrap();
    let response = env.app.clone().oneshot(request).await.unwrap();
    let body = tokio::spawn(drain(response.into_body()));
    let logout = builder("POST", "/api/logout", &second, ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(reply(env.app.clone(), logout).await.status, 204);
    assert_eq!(body.await.unwrap(), Err(()));
}

#[tokio::test]
async fn files_shutdown_is_not_held_up_by_a_download() {
    let env = env().await;
    let mut tunnel = env.tunnel("ssh").await;
    let ticket = env.ticket(&tunnel.sid, "/hang").await;
    let download = raw_download(&env, &ticket).await;
    env.shutdown.cancel();
    let (length, received) = download.finish().await;
    assert!(received < length);
    while tunnel.socket.next().await.is_some() {}
    tokio::time::timeout(Duration::from_secs(5), env.server)
        .await
        .expect("graceful shutdown blocked by a download")
        .unwrap();
}

#[test]
fn files_server_refuses_to_start_with_an_invalid_size_limit() {
    for value in ["0", "2GiB"] {
        let data = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_cracamole-web"))
            .env("CRACAMOLE_ADMIN_PASSWORD", PASSWORD)
            .env("CRACAMOLE_HTTP_BIND", "127.0.0.1:0")
            .env("CRACAMOLE_DATA_DIR", data.path())
            .env("CRACAMOLE_MAX_FILE_BYTES", value)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                panic!("server started with CRACAMOLE_MAX_FILE_BYTES={value}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output().unwrap();
        assert!(!output.status.success(), "{value}");
        let text = [output.stdout, output.stderr].concat();
        assert!(String::from_utf8_lossy(&text).contains("CRACAMOLE_MAX_FILE_BYTES"));
    }
}

#[tokio::test]
async fn files_dropped_download_is_logged_as_cancelled_by_the_client() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let response = env.download(&tunnel.sid, "/endless").await;
    drop(response);
    let line = logged(&tunnel.connection, "download aborted: ").await;
    assert_eq!(line.level, "INFO");
    assert!(
        line.message.contains("reason=client-cancelled "),
        "{}",
        line.message
    );
}

#[tokio::test]
async fn files_browser_upload_reports_reach_the_log_of_their_tunnel() {
    fn diag(args: &[&str]) -> Message {
        let mut text = String::from("4.diag");
        for arg in args {
            text.push_str(&format!(",{}.{arg}", arg.len()));
        }
        text.push(';');
        Message::text(text)
    }
    let env = env().await;
    let mut tunnel = env.tunnel("ssh").await;
    for report in [
        // 不在白名單內的字串、多出的欄位：整筆忽略。
        &[
            "upload-failed",
            "0",
            "/etc/passwd",
            "413",
            "other",
            "1",
            "2",
            "3",
        ][..],
        &[
            "upload-failed",
            "0",
            "chunk",
            "413",
            "other",
            "1",
            "2",
            "3",
            "name",
        ][..],
        &[
            "upload-failed",
            "0",
            "chunk",
            "413",
            "other",
            "7",
            "1024",
            "4096",
        ][..],
        &[
            "upload-failed",
            "0",
            "chunk",
            "403",
            "service",
            "8",
            "0",
            "4096",
        ][..],
        &[
            "upload-exhausted",
            "1",
            "chunk",
            "0",
            "none",
            "9",
            "0",
            "4096",
        ][..],
    ] {
        tunnel.socket.send(diag(report)).await.unwrap();
    }
    let lost = logged(&tunnel.connection, "upload-exhausted").await;
    assert_eq!(lost.level, "WARNING");
    assert_eq!(
        lost.message,
        "browser upload report: upload-exhausted stage=chunk status=0 source=none \
         transfer=9 sent_bytes=0 file_bytes=4096"
    );
    let reports: Vec<_> = lines(&tunnel.connection)
        .into_iter()
        .filter(|line| line.message.starts_with("browser upload report: "))
        .collect();
    assert_eq!(reports.len(), 3, "{reports:?}");
    // 中間設備的 413 是警告，本服務自己的 403 不是。
    assert_eq!(reports[0].level, "WARNING");
    assert!(reports[0].message.contains("status=413 source=other"));
    assert_eq!(reports[1].level, "INFO");
    assert!(reports[1].message.contains("status=403 source=service"));
    assert!(lines(&tunnel.connection)
        .iter()
        .all(|line| !line.raw.contains("passwd")));
}

#[tokio::test]
async fn files_tunnel_limit_is_logged() {
    let env = env().await;
    let mut tunnels = Vec::new();
    for _ in 0..32 {
        tunnels.push(env.tunnel("telnet").await);
    }
    let request = builder("POST", "/api/connections", &env.cookie, ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"name":"n","protocol":"telnet","params":{"hostname":"h"}}).to_string(),
        ))
        .unwrap();
    let created = reply(env.app.clone(), request).await;
    let id = created.json["id"].as_str().unwrap();
    let mut request = format!("ws://{}/api/connections/{id}/tunnel", env.address)
        .into_client_request()
        .unwrap();
    for (name, value) in [
        ("origin", format!("http://{}", env.address)),
        ("cookie", env.cookie.clone()),
        ("sec-websocket-protocol", "guacamole".to_string()),
    ] {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    assert!(connect_async(request).await.is_err());
    let line = logged(id, "limit").await;
    assert_eq!(line.level, "WARNING");
}

#[tokio::test]
async fn files_abort_after_a_failure_is_not_logged_as_a_user_cancel() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = tunnel.sid.clone();
    let id = env.upload(&sid, "/new", 4).await;
    assert_eq!(
        env.upload_call(&sid, &id, "abort?after=failure")
            .await
            .status,
        204
    );
    let line = logged(&tunnel.connection, "upload aborted: ").await;
    assert!(
        line.message
            .starts_with("upload aborted: reason=browser-gave-up "),
        "{}",
        line.message
    );
}

#[tokio::test]
async fn files_info_level_does_not_log_every_chunk() {
    let env = env().await;
    let tunnel = env.tunnel("ssh").await;
    let sid = tunnel.sid.clone();
    let id = env.upload(&sid, "/new", 8).await;
    for (offset, data) in [(0, "ab"), (2, "cd"), (4, "ef"), (6, "gh")] {
        assert_eq!(env.chunk(&sid, &id, offset, data).await.status, 200);
    }
    let done = env.upload_call(&sid, &id, "complete").await;
    assert_eq!(done.status, StatusCode::CREATED);
    logged(&tunnel.connection, "upload completed: bytes=8 ").await;
    let messages: Vec<_> = lines(&tunnel.connection)
        .into_iter()
        .filter(|line| line.transfer.is_some())
        .map(|line| line.message)
        .collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
}
