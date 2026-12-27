#![forbid(unsafe_code)]

mod assets;
mod auth;
/// Startup environment parsing (the WebRTC switch and TURN relay); see
/// [`WebRtcConfig`].
mod config;
mod diag;
/// 工作階段檔案清單、分段上傳與下載 ticket。
mod files;
/// Host 檢查（`CRACAMOLE_ALLOWED_HOSTS`）。
mod host;
/// `/api/keys`: the SSH private key vault.
mod keys;
/// 登入限流。
mod limit;
/// Phase 3 Stage 0d: the daemon→browser H.264 media path (registry, entry and
/// pump) that connects the Stage 0c media channel to the Stage 0b `RtcSession`.
pub mod media;
mod protocols;
mod proxy;
use cracamole_store as store;
/// Phase 3 Stage 0b: server-side H.264 WebRTC sender session. Public so the
/// loopback integration test (and later stages wiring signaling) can reach it.
pub mod rtc;
/// HTTP 服務迴圈與連線逾時、數量上限。
pub mod serve;
mod trust;
mod tunnel;
pub use config::{TurnConfig, WebRtcConfig};
pub use files::{parse_max_file_bytes, DEFAULT_MAX_FILE_BYTES};
pub use host::parse_allowed_hosts;
pub use proxy::parse_trusted_proxies;

use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, MatchedPath, Path, State},
    http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// 限制大型匯入／預覽端點的同時處理數，避免多個 6 MiB 請求同時佔用記憶體。
const MAX_CONCURRENT_IMPORTS: usize = 4;

/// How the web layer reaches the Guacamole daemon.
#[derive(Clone)]
pub enum BackendLink {
    /// In-memory pipes to a daemon in the same process: no socket exists for anything else to use.
    /// Each item carries the daemon-side pipe end, a peer label, and the
    /// session's [`SessionLinks`](guac_session::SessionLinks): the file request
    /// receiver and the optional daemon→web H.264 media channel (Phase 3 Stage 0c): the web
    /// side keeps the mpsc receiver so plugins can deliver encoded access
    /// units without any socket. Phase 3 Stage 0d: the tunnel supplies a real
    /// sender here when a session opens with `?webrtc=1` (and `None` otherwise,
    /// which keeps the classic display path); the receiver is pumped into the
    /// `RtcSession` built by the signaling endpoint.
    Memory(
        tokio::sync::mpsc::Sender<(tokio::io::DuplexStream, String, guac_session::SessionLinks)>,
    ),
    /// A TCP daemon. Only for tests: that socket carries no authentication.
    Tcp(SocketAddr),
}

impl From<SocketAddr> for BackendLink {
    fn from(address: SocketAddr) -> Self {
        Self::Tcp(address)
    }
}

pub struct WebConfig {
    pub username: String,
    pub password: String,
    pub data_dir: PathBuf,
    pub secure_cookie: bool,
    pub trusted_proxies: Vec<std::net::IpAddr>,
    /// `localhost` 與 IP 位址字面值之外，另外接受的主機名稱（見 [`parse_allowed_hosts`]）。
    pub allowed_hosts: Vec<String>,
    pub backend: BackendLink,
    pub shutdown: CancellationToken,
    /// Phase 3 Stage 0d: the daemon→browser media registry, shared by the
    /// tunnel and the signaling endpoint. The owner (main binary) creates one
    /// per process; tests create their own to observe lifecycle.
    pub media_registry: Arc<media::MediaRegistry>,
    /// The server-side WebRTC switch and optional TURN relay, parsed from the
    /// environment once at startup (`CRACAMOLE_WEBRTC`, `CRACAMOLE_TURN_*`).
    pub webrtc: WebRtcConfig,
    /// 單檔上傳／下載上限（`CRACAMOLE_MAX_FILE_BYTES`，見 [`parse_max_file_bytes`]）。
    pub max_file_bytes: u64,
}

struct App {
    auth: auth::Auth,
    store: store::Store,
    keys: store::keys::KeyStore,
    /// Serializes "check name/count, then write" for the key vault.
    key_writes: tokio::sync::Mutex<()>,
    /// Bounds concurrent private key decryption (a deliberately slow KDF).
    key_parses: Arc<Semaphore>,
    backend: BackendLink,
    tunnels: Arc<Semaphore>,
    probes: Arc<Semaphore>,
    imports: Arc<Semaphore>,
    trusted_proxies: Vec<std::net::IpAddr>,
    /// 未受信任來源帶轉送標頭的警告只記一次。
    forwarding_warned: std::sync::atomic::AtomicBool,
    shutdown: CancellationToken,
    media: Arc<media::MediaRegistry>,
    webrtc: WebRtcConfig,
    files: Arc<files::Files>,
}

pub(crate) struct AuthorizedSameOrigin {
    pub expires: std::time::Instant,
    pub cancel: CancellationToken,
}

impl FromRequestParts<Arc<App>> for AuthorizedSameOrigin {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<App>,
    ) -> Result<Self, Self::Rejection> {
        let (expires, cancel) = state.auth.authorize(&parts.headers).await?;
        state.auth.same_origin(&parts.headers)?;
        Ok(Self { expires, cancel })
    }
}

struct ImportGuard {
    _permit: OwnedSemaphorePermit,
}

impl FromRequestParts<Arc<App>> for ImportGuard {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<App>,
    ) -> Result<Self, Self::Rejection> {
        let _ = AuthorizedSameOrigin::from_request_parts(parts, state).await?;
        let permit = state.imports.clone().try_acquire_owned().map_err(|_| {
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, "匯入作業忙碌，請稍後再試")
        })?;
        Ok(Self { _permit: permit })
    }
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: &'static str,
    field: Option<&'static str>,
    /// The failure is already in the log; see [`log_failures`].
    logged: bool,
}
/// Response extension of an [`ApiError`] that was logged where it happened.
#[derive(Clone, Copy)]
struct Logged;
impl ApiError {
    fn logged(mut self) -> Self {
        self.logged = true;
        self
    }
    fn new(status: StatusCode, message: &'static str) -> Self {
        Self {
            status,
            message,
            field: None,
            logged: false,
        }
    }
}
impl From<store::Invalid> for ApiError {
    fn from(invalid: store::Invalid) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: invalid.message,
            field: Some(invalid.field),
            logged: false,
        }
    }
}
impl From<StatusCode> for ApiError {
    fn from(status: StatusCode) -> Self {
        Self::new(
            status,
            match status {
                StatusCode::UNAUTHORIZED => "請先登入",
                StatusCode::FORBIDDEN => "來源驗證失敗",
                _ => "請求失敗",
            },
        )
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.field {
            Some(field) => json!({"error":self.message,"field":field}),
            None => json!({"error":self.message}),
        };
        let mut response = (self.status, Json(body)).into_response();
        if self.logged {
            response.extensions_mut().insert(Logged);
        }
        response
    }
}

/// Every server error has a log line, and so has this service's own 403 or 413, to tell them
/// from one made by something in between. The route is logged as its pattern: the path itself
/// can hold a download ticket or an upload id.
async fn log_failures(request: axum::extract::Request, next: Next) -> Response {
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let response = next.run(request).await;
    let status = response.status();
    if response.extensions().get::<Logged>().is_none() {
        let route = route.as_deref().unwrap_or("-");
        if status.is_server_error() {
            tracing::warn!("HTTP {} from {method} {route}", status.as_u16());
        } else if matches!(
            status,
            StatusCode::FORBIDDEN | StatusCode::PAYLOAD_TOO_LARGE
        ) {
            tracing::info!("HTTP {} from {method} {route}", status.as_u16());
        }
    }
    response
}
fn storage_error(error: std::io::Error) -> ApiError {
    // `Store::save` reports a rejected key reference this way.
    if error.kind() == std::io::ErrorKind::InvalidInput {
        if let Some(invalid) = error
            .get_ref()
            .and_then(|e| e.downcast_ref::<store::Invalid>())
        {
            return ApiError {
                status: StatusCode::BAD_REQUEST,
                message: invalid.message,
                field: Some(invalid.field),
                logged: false,
            };
        }
    }
    tracing::error!("connection storage failed: {error}");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "無法保存連線設定").logged()
}

pub async fn router(config: WebConfig) -> Result<Router, String> {
    let app = Arc::new(App {
        auth: auth::Auth::new(config.username, config.password, config.secure_cookie).await?,
        store: store::Store::open(config.data_dir.clone())
            .await
            .map_err(|e| e.to_string())?,
        keys: store::keys::KeyStore::open(config.data_dir)
            .await
            .map_err(|e| e.to_string())?,
        key_writes: tokio::sync::Mutex::new(()),
        key_parses: Arc::new(Semaphore::new(keys::MAX_CONCURRENT_KEY_PARSES)),
        backend: config.backend,
        tunnels: Arc::new(Semaphore::new(tunnel::MAX_TUNNELS)),
        probes: Arc::new(Semaphore::new(4)),
        imports: Arc::new(Semaphore::new(MAX_CONCURRENT_IMPORTS)),
        trusted_proxies: config.trusted_proxies,
        forwarding_warned: Default::default(),
        shutdown: config.shutdown,
        media: config.media_registry,
        webrtc: config.webrtc,
        files: files::Files::new(config.max_file_bytes),
    });
    let hosts = Arc::new(host::HostGuard::new(config.allowed_hosts));
    Ok(Router::new()
        .route("/", get(|| async { Html(assets::index()) }))
        .route("/assets/{*path}", get(asset))
        .route("/health", get(|| async { Json(json!({"status":"ok"})) }))
        .route(
            "/api/login",
            post(login).layer(middleware::from_fn(serve::limit_body_read)),
        )
        .route("/api/logout", post(logout))
        .route("/api/session", get(session))
        .route("/api/protocols", get(protocols::list))
        .route("/api/connections", get(list).post(create))
        .route("/api/connections/rename-group", post(rename_group))
        .route(
            "/api/connections/import",
            post(import_connections).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .route("/api/connections/export", post(export_connections))
        .route(
            "/api/connections/import-preview",
            post(import_preview).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .route(
            "/api/connections/{id}",
            get(detail).put(update).delete(remove),
        )
        .route("/api/connections/{id}/tunnel", get(tunnel::upgrade))
        .route(
            "/api/connections/{id}/webrtc",
            // 這個 handler 解析內容後才驗證登入。
            post(tunnel::webrtc_signal).layer(middleware::from_fn(serve::limit_body_read)),
        )
        .route(
            "/api/connections/{id}/certificate",
            post(trust::certificate),
        )
        .route("/api/connections/{id}/host-key", post(trust::host_key))
        .route("/api/identity-probe", post(trust::draft_identity))
        .route("/api/keys", get(keys::list).post(keys::create))
        .route("/api/keys/{id}", put(keys::update).delete(keys::remove))
        .route("/api/logs", get(get_logs))
        .merge(files::routes())
        .layer(DefaultBodyLimit::max(128 * 1024))
        .layer(middleware::from_fn_with_state(
            hosts,
            host::require_allowed_host,
        ))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn(log_failures))
        .with_state(app))
}

async fn asset(Path(path): Path<String>, headers: HeaderMap) -> Result<Response, ApiError> {
    let (path, versioned) = match path.split_once('/') {
        Some((version, rest)) if version == assets::version() => (rest, true),
        _ => (path.as_str(), false),
    };
    let asset =
        assets::find(path).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到檔案"))?;
    let etag = asset.etag();
    let matched = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| {
            let value = value.trim();
            value == "*" || value.strip_prefix("W/").unwrap_or(value) == etag
        });
    let mut response = if matched {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, asset.mime)], asset.body).into_response()
    };
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(etag).expect("static digest is a valid header"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if versioned {
            "public, max-age=31536000, immutable"
        } else {
            "private, no-cache"
        }),
    );
    Ok(response)
}

async fn security_headers(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    for (name,value) in [
        ("x-content-type-options","nosniff"), ("referrer-policy","no-referrer"),
        ("content-security-policy","default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'"),
    ] {response.headers_mut().insert(name,HeaderValue::from_static(value));}
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
}
async fn login(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(login): Json<Login>,
) -> Result<Response, ApiError> {
    proxy::warn_untrusted_forwarding(
        &headers,
        peer.ip(),
        &app.trusted_proxies,
        &app.forwarding_warned,
    );
    app.auth.same_origin(&headers)?;
    let source_ip = proxy::client_ip(&headers, peer.ip(), &app.trusted_proxies)?;
    let token = app
        .auth
        .login(source_ip, login.username, login.password)
        .await
        .map_err(|status| {
            tracing::warn!(
                "web login failed from {}: HTTP {}",
                source_ip,
                status.as_u16()
            );
            ApiError::new(
                status,
                if status == StatusCode::TOO_MANY_REQUESTS {
                    "登入嘗試過於頻繁，請稍後重試"
                } else {
                    "帳號或密碼不正確"
                },
            )
        })?;
    tracing::info!("web login succeeded from {}", source_ip);
    Ok((
        [(header::SET_COOKIE, app.auth.cookie(&token))],
        Json(json!({"authenticated":true})),
    )
        .into_response())
}
async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, ApiError> {
    app.auth.same_origin(&headers)?;
    if app.auth.logout(&headers).await {
        tracing::info!("web logout");
    }
    Ok((
        [(
            header::SET_COOKIE,
            format!(
                "{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
                auth::COOKIE
            ),
        )],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}
async fn session(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    app.auth.authorize(&headers).await?;
    // The `webrtc` field is the server-side switch (CRACAMOLE_WEBRTC): the
    // browser reads it once at boot and resolves it per session (the gate in
    // web/js/session/webrtc-gate.js). Off means the browser never attempts
    // the H.264 media path and every session runs on the classic display.
    Ok(Json(
        json!({"authenticated":true, "webrtc": app.webrtc.enabled}),
    ))
}
async fn list(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<Vec<store::PublicConnection>>, ApiError> {
    app.auth.authorize(&headers).await?;
    Ok(Json(app.store.list().await))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportRequest {
    ids: Vec<String>,
    format: Option<String>,
}

async fn export_connections(
    State(app): State<Arc<App>>,
    _auth: AuthorizedSameOrigin,
    Json(request): Json<ExportRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if request.ids.is_empty() || request.ids.len() > 100 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "請選擇 1 至 100 筆連線",
        ));
    }
    let mut ids = std::collections::HashSet::new();
    if request.ids.iter().any(|id| !ids.insert(id)) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "連線不可重複選取"));
    }
    let connections = app.store.list().await;
    let selected: Vec<_> = connections
        .into_iter()
        .filter(|c| ids.contains(&c.id))
        .collect();
    if selected.len() != ids.len() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "找不到連線，請重新整理",
        ));
    }
    let result = match request.format.as_deref().unwrap_or("json") {
        "json" => store::portable::export(&selected),
        "uri" => store::portable::export_uris(&selected),
        _ => return Err(ApiError::new(StatusCode::BAD_REQUEST, "不支援的交換格式")),
    };
    let content = result
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "無法匯出設定，請檢查內容與大小"))?;
    Ok(Json(json!({"content": content})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportRequest {
    content: String,
}

async fn import_preview(
    _guard: ImportGuard,
    Json(request): Json<ImportRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let connections = store::portable::import(&request.content).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "交換資料格式無效、包含機密或超過限制",
        )
    })?;
    Ok(Json(json!({"connections": connections})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameGroupRequest {
    old: String,
    new: String,
}

async fn rename_group(
    State(app): State<Arc<App>>,
    _auth: AuthorizedSameOrigin,
    Json(request): Json<RenameGroupRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let count = app
        .store
        .rename_group(&request.old, &request.new)
        .await
        .map_err(storage_error)??;
    if count == 0 {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "找不到群組，請重新整理",
        ));
    }
    Ok(Json(json!({"count": count})))
}
async fn import_connections(
    State(app): State<Arc<App>>,
    _guard: ImportGuard,
    Json(request): Json<ImportRequest>,
) -> Result<Response, ApiError> {
    let drafts = store::portable::import(&request.content).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "交換資料格式無效、包含機密或超過限制",
        )
    })?;
    let created = app
        .store
        .import_new(drafts)
        .await
        .map_err(storage_error)??;
    Ok((StatusCode::CREATED, Json(json!({"count": created.len()}))).into_response())
}
async fn detail(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<store::PublicConnection>, ApiError> {
    app.auth.authorize(&headers).await?;
    app.store
        .get(&id)
        .await
        .map(|c| Json(c.public()))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到連線"))
}
async fn create(
    State(app): State<Arc<App>>,
    _auth: AuthorizedSameOrigin,
    Json(draft): Json<store::Draft>,
) -> Result<Response, ApiError> {
    store::validate(&draft)?;
    let connection = app
        .store
        .save(None, draft)
        .await
        .map_err(storage_error)?
        .unwrap();
    tracing::info!("connection created: {}", connection.id);
    Ok((StatusCode::CREATED, Json(connection)).into_response())
}
async fn update(
    State(app): State<Arc<App>>,
    _auth: AuthorizedSameOrigin,
    Path(id): Path<String>,
    Json(draft): Json<store::Draft>,
) -> Result<Json<store::PublicConnection>, ApiError> {
    store::validate(&draft)?;
    let connection = app
        .store
        .save(Some(&id), draft)
        .await
        .map_err(storage_error)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到連線"))?;
    tracing::info!("connection updated: {}", connection.id);
    Ok(Json(connection))
}
async fn remove(
    State(app): State<Arc<App>>,
    _auth: AuthorizedSameOrigin,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if app.store.delete(&id).await.map_err(storage_error)? {
        tracing::info!("connection deleted: {id}");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "找不到連線"))
    }
}

#[derive(Deserialize)]
struct LogQuery {
    limit: Option<usize>,
    level: Option<String>,
}

async fn get_logs(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<LogQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    app.auth.authorize(&headers).await?;
    let logs = guacd::logging::recent_logs(query.limit, query.level.as_deref());
    Ok(Json(json!({ "logs": logs })))
}
