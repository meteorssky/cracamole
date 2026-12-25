//! 工作階段的檔案交換：清單、分段上傳與一次性 ticket 下載。
//!
//! 檔案內容不走 Guacamole 指令通道；每條 tunnel 持有一個
//! `mpsc::Sender<FileRequest>`，以 tunnel 的連線 id 登記在本行程。
//! `{sid}` 不是授權憑證，每個請求仍須登入。
//!
//! 任何日誌都不得包含檔案內容、遠端路徑、檔名、ticket 或 upload id。
//!
//! 每次傳輸有一個本行程遞增的編號（與 ticket、upload id 無關），寫在日誌的識別欄。
//! 一次失敗只記一行：外掛把失敗的步驟留在 [`FileTrace`]，由這裡寫出。

use crate::{ApiError, App, AuthorizedSameOrigin};
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use guac_session::{
    FileEntry, FileError, FileKind, FileRead, FileReply, FileRequest, FileTrace, WriteChunk,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore},
    time::{sleep_until, timeout, timeout_at, Instant},
};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, Span};

/// 單檔上限的預設值（`CRACAMOLE_MAX_FILE_BYTES`）。
pub const DEFAULT_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// 每條 tunnel 的檔案請求佇列長度。
pub(crate) const REQUEST_CAPACITY: usize = 8;

/// 上傳單塊上限。
const CHUNK_SIZE: usize = 1024 * 1024;
/// 每個工作階段同時傳輸（上傳＋下載）上限，與後端一致。
const SESSION_TRANSFERS: usize = 4;
/// 全域未完成上傳上限。
const MAX_UPLOADS: usize = 16;
/// 保留中的已結束上傳結果上限（超過時丟最舊的）。
const MAX_FINISHED_UPLOADS: usize = 64;
/// 全域未使用 ticket 上限。
const MAX_TICKETS: usize = 64;
/// 同一上傳同時接收中的 chunk 上限（限制暫存記憶體）。
const CHUNK_REQUESTS: usize = 4;
const MAX_PATH_BYTES: usize = 4096;

/// 清單、Stat、開檔等單次請求的時限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 上傳沒有收到任何 body bytes、下載來源沒有任何資料的時限。
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 上傳的 received 沒有前進的時限；單一 chunk 請求的總時限相同。
/// 1 MiB／600 秒約 1.8 KB/s，低於此速度的請求不會無限佔用資源。
const PROGRESS_TIMEOUT: Duration = Duration::from_secs(600);
/// 把一塊交給外掛（等遠端消化前一塊）的時限。
const FORWARD_TIMEOUT: Duration = Duration::from_secs(60);
/// 送出 `Finish` 後等待遠端提交的時限。
const COMMIT_TIMEOUT: Duration = Duration::from_secs(300);
/// 上傳結果保留時間，供回應遺失後重送 complete。
const RESULT_TTL: Duration = Duration::from_secs(60);
const TICKET_TTL: Duration = Duration::from_secs(60);

/// 解析 `CRACAMOLE_MAX_FILE_BYTES`；未設定或空字串採預設值。
///
/// # Errors
///
/// 值不是正整數（含 0、負數、單位字尾或超出 u64）時回傳說明，服務不得啟動。
pub fn parse_max_file_bytes(value: Option<&str>) -> Result<u64, String> {
    let value = value.map(str::trim).unwrap_or_default();
    if value.is_empty() {
        return Ok(DEFAULT_MAX_FILE_BYTES);
    }
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse::<u64>().ok())
        .flatten()
        .filter(|&bytes| bytes > 0)
        .ok_or_else(|| {
            "CRACAMOLE_MAX_FILE_BYTES 無效：須為大於 0 的十進位位元組數，例如 2147483648"
                .to_string()
        })
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn random_token() -> String {
    rand::random::<[u8; 32]>()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 請求或傳輸失敗的原因。
#[derive(Debug, Clone, Copy)]
enum Failure {
    File(FileError),
    /// 檔案通道已關閉（協定不支援或未啟用）。
    Closed,
    Timeout,
    /// tunnel 結束、登出、到期、關機或上傳已中止。
    Ended,
}

impl Failure {
    /// The error class in the log.
    fn class(self) -> &'static str {
        match self {
            Self::File(FileError::NotFound) => "not-found",
            Self::File(FileError::Forbidden) => "forbidden",
            Self::File(FileError::Exists) => "exists",
            Self::File(FileError::TooLarge) => "too-large",
            Self::File(FileError::Invalid) => "invalid",
            Self::File(FileError::Busy) => "busy",
            Self::File(FileError::Unavailable) => "unavailable",
            Self::File(FileError::Cancelled) => "cancelled",
            Self::File(FileError::Failed) => "failed",
            Self::Closed => "closed",
            Self::Timeout => "timeout",
            Self::Ended => "ended",
        }
    }

    /// Something a user can run into in normal use; not worth a warning.
    fn expected(self) -> bool {
        !matches!(
            self,
            Self::File(FileError::Unavailable | FileError::Failed) | Self::Timeout
        )
    }
}

/// One line about a failed operation: the step, the class and the SFTP status name.
fn report(
    span: &Span,
    operation: &'static str,
    failure: Failure,
    trace: Option<&FileTrace>,
    step: &'static str,
) {
    let note = trace.and_then(FileTrace::failure);
    let step = note.map_or(step, |note| note.step);
    let sftp = note.and_then(|note| note.status).unwrap_or("-");
    let error = failure.class();
    if failure.expected() {
        tracing::info!(parent: span, "{operation} rejected: step={step} error={error} sftp={sftp}");
    } else {
        tracing::warn!(parent: span, "{operation} failed: step={step} error={error} sftp={sftp}");
    }
}

/// [`report`] and the response for it.
fn failed(
    span: &Span,
    operation: &'static str,
    failure: Failure,
    trace: Option<&FileTrace>,
    step: &'static str,
) -> ApiError {
    report(span, operation, failure, trace, step);
    ApiError::from(failure).logged()
}

/// 一次傳輸在日誌裡的身分。
#[derive(Clone)]
struct Transfer {
    number: u64,
    span: Span,
    started: Instant,
}

impl Transfer {
    fn new(number: u64, session: &Span) -> Self {
        Self {
            number,
            span: tracing::error_span!(parent: session, "transfer", transfer = number),
            started: Instant::now(),
        }
    }

    fn trace(&self) -> FileTrace {
        FileTrace::new(self.span.clone())
    }

    fn completed(&self, operation: &'static str, bytes: u64) {
        let millis = self.started.elapsed().as_millis();
        let rate = u128::from(bytes) * 1000 / millis.max(1) / 1024;
        tracing::info!(
            parent: &self.span,
            "{operation} completed: bytes={bytes} duration_ms={millis} average_kib_s={rate}"
        );
    }

    fn aborted(&self, operation: &'static str, reason: &'static str, bytes: u64, size: u64) {
        let millis = self.started.elapsed().as_millis();
        tracing::info!(
            parent: &self.span,
            "{operation} aborted: reason={reason} bytes={bytes}/{size} duration_ms={millis}"
        );
    }
}

impl From<Failure> for ApiError {
    fn from(failure: Failure) -> Self {
        let (status, message) = match failure {
            Failure::File(FileError::NotFound) => (StatusCode::NOT_FOUND, "找不到檔案或資料夾"),
            Failure::File(FileError::Forbidden) => (StatusCode::FORBIDDEN, "沒有權限執行此操作"),
            Failure::File(FileError::Exists) => (StatusCode::CONFLICT, "同名項目已存在"),
            Failure::File(FileError::TooLarge) => (StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE),
            Failure::File(FileError::Invalid) => (StatusCode::BAD_REQUEST, "路徑無效"),
            Failure::File(FileError::Busy) => (StatusCode::TOO_MANY_REQUESTS, BUSY),
            Failure::File(FileError::Unavailable) | Failure::Closed => (
                StatusCode::SERVICE_UNAVAILABLE,
                "此連線未啟用檔案傳輸或遠端不支援",
            ),
            Failure::File(FileError::Cancelled) | Failure::Ended => {
                (StatusCode::NOT_FOUND, "傳輸或工作階段已結束")
            }
            Failure::File(FileError::Failed) => (StatusCode::BAD_GATEWAY, "遠端檔案操作失敗"),
            Failure::Timeout => (StatusCode::GATEWAY_TIMEOUT, "遠端回應逾時"),
        };
        ApiError::new(status, message)
    }
}

const TOO_LARGE: &str = "檔案超過單檔大小上限";
const BUSY: &str = "同時傳輸太多，請稍後再試";

fn busy() -> ApiError {
    ApiError::new(StatusCode::TOO_MANY_REQUESTS, BUSY)
}

fn too_large() -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE)
}

fn ended() -> ApiError {
    Failure::Ended.into()
}

/// 一次登入（cookie session）的生命週期。
#[derive(Clone)]
struct Login {
    cancel: CancellationToken,
    expires: Instant,
}

impl Login {
    fn new(cancel: CancellationToken, expires: std::time::Instant) -> Self {
        Self {
            cancel,
            expires: Instant::from_std(expires),
        }
    }
}

/// 一項操作必須立即停止的所有條件。
#[derive(Clone)]
struct Scope {
    tunnel: CancellationToken,
    /// 開啟 tunnel 的登入與發出請求的登入。
    logins: [CancellationToken; 2],
    expires: Instant,
    shutdown: CancellationToken,
}

impl Scope {
    async fn ended(&self) {
        tokio::select! {
            _ = self.tunnel.cancelled() => {}
            _ = self.logins[0].cancelled() => {}
            _ = self.logins[1].cancelled() => {}
            _ = self.shutdown.cancelled() => {}
            _ = sleep_until(self.expires) => {}
        }
    }

    /// Why the scope ended, for the log.
    fn reason(&self) -> &'static str {
        if self.shutdown.is_cancelled() {
            "shutdown"
        } else if Instant::now() >= self.expires {
            "login-expired"
        } else if self.logins.iter().any(CancellationToken::is_cancelled) {
            "logout"
        } else if self.tunnel.is_cancelled() {
            "session-ended"
        } else {
            "cancelled"
        }
    }

    fn is_ended(&self) -> bool {
        self.tunnel.is_cancelled()
            || self.logins.iter().any(CancellationToken::is_cancelled)
            || self.shutdown.is_cancelled()
            || Instant::now() >= self.expires
    }
}

/// 一條 tunnel 的檔案服務。
struct FileSession {
    requests: mpsc::Sender<FileRequest>,
    cancel: CancellationToken,
    login: Login,
    transfers: Arc<Semaphore>,
    /// The tunnel's span.
    span: Span,
}

impl FileSession {
    fn scope(&self, login: &Login, shutdown: &CancellationToken) -> Scope {
        Scope {
            tunnel: self.cancel.clone(),
            logins: [self.login.cancel.clone(), login.cancel.clone()],
            expires: self.login.expires.min(login.expires),
            shutdown: shutdown.clone(),
        }
    }

    /// 送出一個請求並等待回覆；放棄時丟棄回覆端，讓外掛可提早停止。
    async fn request<T>(
        &self,
        scope: &Scope,
        make: impl FnOnce(FileReply<T>) -> FileRequest,
    ) -> Result<T, Failure> {
        let (reply, answer) = oneshot::channel();
        let request = make(reply);
        let exchange = async {
            self.requests
                .send(request)
                .await
                .map_err(|_| Failure::Closed)?;
            answer
                .await
                .map_err(|_| Failure::Closed)?
                .map_err(Failure::File)
        };
        tokio::select! {
            biased;
            _ = scope.ended() => Err(Failure::Ended),
            result = timeout(REQUEST_TIMEOUT, exchange) => result.unwrap_or(Err(Failure::Timeout)),
        }
    }
}

struct Open {
    chunks: mpsc::Sender<WriteChunk>,
    reply: oneshot::Receiver<Result<u64, FileError>>,
}

struct Upload {
    log: Transfer,
    /// Where the plugin says what step of the write failed.
    trace: FileTrace,
    sid: String,
    size: u64,
    scope: Scope,
    received: AtomicU64,
    /// `None` 表示已進入提交或已結束。
    open: tokio::sync::Mutex<Option<Open>>,
    committing: AtomicBool,
    result: watch::Sender<Option<Result<u64, Failure>>>,
    /// 放棄此上傳。
    abort: CancellationToken,
    /// 已有結果。
    finished: CancellationToken,
    created: Instant,
    /// （最後收到 body bytes, 最後一次 received 前進）
    activity: Mutex<(Instant, Instant)>,
    chunk_requests: Arc<Semaphore>,
    permit: Mutex<Option<OwnedSemaphorePermit>>,
}

impl Upload {
    fn received(&self) -> u64 {
        self.received.load(Ordering::SeqCst)
    }

    fn outcome(&self) -> Option<Result<u64, Failure>> {
        *self.result.borrow()
    }

    /// 記下第一個結果並釋放傳輸名額。`detail` 是失敗的步驟，或中止的原因。
    fn finish(&self, outcome: Result<u64, Failure>, detail: &'static str) {
        let first = self.result.send_if_modified(|result| {
            let first = result.is_none();
            if first {
                *result = Some(outcome);
            }
            first
        });
        if first {
            match outcome {
                Ok(bytes) => self.log.completed("upload", bytes),
                Err(Failure::Ended | Failure::File(FileError::Cancelled)) => {
                    self.log
                        .aborted("upload", detail, self.received(), self.size)
                }
                Err(failure) => {
                    report(&self.log.span, "upload", failure, Some(&self.trace), detail)
                }
            }
        }
        locked(&self.permit).take();
        self.finished.cancel();
    }

    /// 放棄：丟棄通道（沒有 `Finish`），外掛據此清除暫存檔。
    async fn discard(&self, reason: &'static str) {
        self.abort.cancel();
        let mut open = self.open.lock().await.take();
        // 提交中的結果由提交工作記錄。
        if !self.committing.load(Ordering::SeqCst) {
            // 外掛可能早已放棄；那時結果是它的錯誤，不是這次中止。
            let gave_up = open
                .as_mut()
                .and_then(|open| open.reply.try_recv().ok())
                .and_then(Result::err)
                .filter(|error| *error != FileError::Cancelled);
            match gave_up {
                Some(error) => self.finish(Err(Failure::File(error)), "write"),
                None => self.finish(Err(Failure::Ended), reason),
            }
        }
        drop(open);
    }

    fn touch_body(&self) {
        locked(&self.activity).0 = Instant::now();
    }

    fn touch_progress(&self) {
        let now = Instant::now();
        *locked(&self.activity) = (now, now);
    }

    fn deadline(&self) -> Instant {
        let (body, progress) = *locked(&self.activity);
        (body + IDLE_TIMEOUT).min(progress + PROGRESS_TIMEOUT)
    }
}

struct Ticket {
    number: u64,
    sid: String,
    path: String,
    login: Login,
    expires: Instant,
}

/// 本行程的檔案工作階段、上傳與下載 ticket。
pub(crate) struct Files {
    max_bytes: u64,
    /// 傳輸編號；只供日誌串起同一次傳輸。
    transfers: AtomicU64,
    sessions: Mutex<HashMap<String, Arc<FileSession>>>,
    uploads: Mutex<HashMap<String, Arc<Upload>>>,
    tickets: Mutex<HashMap<String, Ticket>>,
}

/// tunnel 持有；丟棄即移除登記並中止傳輸。
pub(crate) struct Registration {
    files: Arc<Files>,
    sid: String,
    session: Arc<FileSession>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.session.cancel.cancel();
        let mut sessions = locked(&self.files.sessions);
        if sessions
            .get(&self.sid)
            .is_some_and(|current| Arc::ptr_eq(current, &self.session))
        {
            sessions.remove(&self.sid);
        }
        drop(sessions);
        locked(&self.files.tickets).retain(|_, ticket| ticket.sid != self.sid);
    }
}

impl Files {
    pub(crate) fn new(max_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            max_bytes,
            transfers: AtomicU64::new(0),
            sessions: Mutex::default(),
            uploads: Mutex::default(),
            tickets: Mutex::default(),
        })
    }

    fn next_transfer(&self) -> u64 {
        self.transfers.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(crate) fn register(
        self: &Arc<Self>,
        sid: &str,
        requests: mpsc::Sender<FileRequest>,
        login: CancellationToken,
        expires: std::time::Instant,
        span: Span,
    ) -> Registration {
        let session = Arc::new(FileSession {
            requests,
            cancel: CancellationToken::new(),
            login: Login::new(login, expires),
            transfers: Arc::new(Semaphore::new(SESSION_TRANSFERS)),
            span,
        });
        locked(&self.sessions).insert(sid.to_owned(), session.clone());
        Registration {
            files: self.clone(),
            sid: sid.to_owned(),
            session,
        }
    }

    fn session(&self, sid: &str) -> Result<Arc<FileSession>, ApiError> {
        locked(&self.sessions)
            .get(sid)
            .cloned()
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到工作階段或工作階段已結束"))
    }

    /// 已登記、未結束且檔案通道仍開著的工作階段。
    fn usable(
        &self,
        sid: &str,
        login: &Login,
        shutdown: &CancellationToken,
    ) -> Result<(Arc<FileSession>, Scope), ApiError> {
        let session = self.session(sid)?;
        let scope = session.scope(login, shutdown);
        if scope.is_ended() {
            return Err(ended());
        }
        if session.requests.is_closed() {
            return Err(failed(
                &session.span,
                "file request",
                Failure::Closed,
                None,
                "channel",
            ));
        }
        Ok((session, scope))
    }

    fn upload(&self, sid: &str, id: &str) -> Result<Arc<Upload>, ApiError> {
        locked(&self.uploads)
            .get(id)
            .filter(|upload| upload.sid == sid)
            .cloned()
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "找不到上傳或上傳已中止"))
    }

    fn insert_upload(&self, id: String, upload: Arc<Upload>) -> Result<(), ApiError> {
        let mut uploads = locked(&self.uploads);
        let finished = uploads
            .values()
            .filter(|u| u.finished.is_cancelled())
            .count();
        if uploads.len() - finished >= MAX_UPLOADS {
            return Err(busy());
        }
        if finished >= MAX_FINISHED_UPLOADS {
            let oldest = uploads
                .iter()
                .filter(|(_, u)| u.finished.is_cancelled())
                .min_by_key(|(_, u)| u.created)
                .map(|(id, _)| id.clone());
            if let Some(oldest) = oldest {
                uploads.remove(&oldest);
            }
        }
        uploads.insert(id, upload);
        Ok(())
    }
}

/// 上傳的生命週期：閒置與外部事件中止，結束後保留結果一段時間。
async fn supervise(files: Arc<Files>, id: String, upload: Arc<Upload>) {
    let scope = upload.scope.clone();
    let mut deadline = upload.deadline();
    // `None`：已有結果；否則是放棄的原因。
    let stopped = loop {
        tokio::select! {
            biased;
            _ = upload.finished.cancelled() => break None,
            _ = upload.abort.cancelled() => break Some("user-cancelled"),
            _ = scope.ended() => break Some(scope.reason()),
            _ = sleep_until(deadline) => {
                if upload.committing.load(Ordering::SeqCst) {
                    deadline = Instant::now() + IDLE_TIMEOUT;
                } else if upload.open.try_lock().is_err() {
                    // 正在轉送給遠端；由轉送時限負責。
                    upload.touch_body();
                    deadline = upload.deadline();
                } else {
                    deadline = upload.deadline();
                    if Instant::now() >= deadline {
                        break Some("idle");
                    }
                }
            }
        }
    };
    match stopped {
        None if !upload.abort.is_cancelled() => tokio::select! {
            _ = tokio::time::sleep(RESULT_TTL) => {}
            _ = upload.abort.cancelled() => {}
            _ = scope.ended() => {}
        },
        stopped => upload.discard(stopped.unwrap_or("user-cancelled")).await,
    }
    locked(&files.uploads).remove(&id);
}

pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/sessions/{sid}/files/list", post(list))
        .route("/api/sessions/{sid}/files/ticket", post(ticket))
        .route("/api/sessions/{sid}/files/uploads", post(create))
        .route(
            "/api/sessions/{sid}/files/uploads/{upload_id}/chunk",
            // 實際上限由 `read_chunk` 邊收邊檢查。
            post(chunk).layer(DefaultBodyLimit::max(CHUNK_SIZE)),
        )
        .route(
            "/api/sessions/{sid}/files/uploads/{upload_id}/status",
            post(status),
        )
        .route(
            "/api/sessions/{sid}/files/uploads/{upload_id}/complete",
            post(complete),
        )
        .route(
            "/api/sessions/{sid}/files/uploads/{upload_id}/abort",
            post(abort),
        )
        .route("/api/downloads/{ticket}", get(download))
}

fn valid_path(path: &str) -> Result<(), ApiError> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains('\0') {
        return Err(Failure::File(FileError::Invalid).into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListRequest {
    path: Option<String>,
}

async fn list(
    State(app): State<Arc<App>>,
    Path(sid): Path<String>,
    auth: AuthorizedSameOrigin,
    Json(request): Json<ListRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(path) = &request.path {
        valid_path(path)?;
    }
    let login = Login::new(auth.cancel, auth.expires);
    let (session, scope) = app.files.usable(&sid, &login, &app.shutdown)?;
    let trace = FileTrace::new(session.span.clone());
    let listing = session
        .request(&scope, |reply| FileRequest::List {
            path: request.path,
            reply,
            trace: trace.clone(),
        })
        .await
        .map_err(|failure| failed(&session.span, "list", failure, Some(&trace), "list"))?;
    let entries: Vec<_> = listing.entries.into_iter().map(entry_json).collect();
    Ok(Json(json!({
        "path": listing.path,
        "entries": entries,
        "truncated": listing.truncated,
        "can_upload": listing.can_upload,
        "can_download": listing.can_download,
    })))
}

fn entry_json(entry: FileEntry) -> serde_json::Value {
    let kind = match entry.kind {
        FileKind::File => "file",
        FileKind::Directory => "directory",
        FileKind::Other => "other",
    };
    json!({
        "name": entry.name,
        "kind": kind,
        "size": entry.size,
        "modified": entry.modified,
        "operable": entry.operable,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketRequest {
    path: String,
}

async fn ticket(
    State(app): State<Arc<App>>,
    Path(sid): Path<String>,
    auth: AuthorizedSameOrigin,
    Json(request): Json<TicketRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    valid_path(&request.path)?;
    let login = Login::new(auth.cancel, auth.expires);
    let (session, scope) = app.files.usable(&sid, &login, &app.shutdown)?;
    let log = Transfer::new(app.files.next_transfer(), &session.span);
    let trace = log.trace();
    let path = request.path.clone();
    let entry = session
        .request(&scope, |reply| FileRequest::Stat {
            path,
            reply,
            trace: trace.clone(),
        })
        .await
        .map_err(|failure| failed(&log.span, "download", failure, Some(&trace), "stat"))?;
    if entry.kind != FileKind::File || !entry.operable {
        report(
            &log.span,
            "download",
            Failure::File(FileError::Invalid),
            None,
            "stat",
        );
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "此項目無法下載"));
    }
    if entry.size.is_some_and(|size| size > app.files.max_bytes) {
        report(
            &log.span,
            "download",
            Failure::File(FileError::TooLarge),
            None,
            "stat",
        );
        return Err(too_large().logged());
    }
    let ticket = random_token();
    {
        let now = Instant::now();
        let mut tickets = locked(&app.files.tickets);
        tickets.retain(|_, ticket| ticket.expires > now && !ticket.login.cancel.is_cancelled());
        if tickets.len() >= MAX_TICKETS {
            report(
                &log.span,
                "download",
                Failure::File(FileError::Busy),
                None,
                "ticket",
            );
            return Err(busy());
        }
        tickets.insert(
            ticket.clone(),
            Ticket {
                number: log.number,
                sid,
                path: request.path,
                login,
                expires: now + TICKET_TTL,
            },
        );
    }
    Ok(Json(
        json!({"ticket": ticket, "name": entry.name, "size": entry.size}),
    ))
}

async fn download(
    State(app): State<Arc<App>>,
    Path(ticket): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let (expires, cancel) = app.auth.authorize(&headers).await?;
    // axum 會把 HEAD 交給 GET 路由；不可因此用掉 ticket。
    if method != Method::GET {
        return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let ticket = locked(&app.files.tickets)
        .remove(&ticket)
        .filter(|t| t.expires > Instant::now() && !t.login.cancel.is_cancelled())
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "下載連結無效或已過期"))?;
    let login = Login::new(cancel, expires);
    let (session, mut scope) = app.files.usable(&ticket.sid, &login, &app.shutdown)?;
    // 建立 ticket 的登入若不同，其到期時間同樣適用。
    scope.expires = scope.expires.min(ticket.login.expires);
    let log = Transfer::new(ticket.number, &session.span);
    let trace = log.trace();
    let fail = |failure, step| failed(&log.span, "download", failure, Some(&trace), step);
    let permit = session.transfers.clone().try_acquire_owned().map_err(|_| {
        report(
            &log.span,
            "download",
            Failure::File(FileError::Busy),
            None,
            "open",
        );
        busy()
    })?;
    let path = ticket.path;
    let FileRead {
        name,
        size,
        mut chunks,
    } = session
        .request(&scope, |reply| FileRequest::Read {
            path,
            reply,
            trace: trace.clone(),
        })
        .await
        .map_err(|failure| fail(failure, "open"))?;
    // 回應一定帶 Content-Length，才能讓截斷的下載被看出來。
    let size = size.ok_or_else(|| fail(Failure::File(FileError::Failed), "size"))?;
    if size > app.files.max_bytes {
        fail(Failure::File(FileError::TooLarge), "size");
        return Err(too_large().logged());
    }
    tracing::info!(parent: &log.span, "download started: bytes={size}");
    let body = if size == 0 {
        // 長度 0 的 body 不會被讀取，須在回應前確認來源正常結束。
        let next = tokio::select! {
            biased;
            _ = scope.ended() => {
                log.aborted("download", scope.reason(), 0, 0);
                return Err(ended());
            }
            next = timeout(IDLE_TIMEOUT, chunks.recv()) => next,
        };
        match next {
            Ok(None) => {
                log.completed("download", 0);
                Body::empty()
            }
            Ok(Some(Err(error))) => return Err(fail(Failure::File(error), "read")),
            Ok(Some(Ok(_))) => return Err(fail(Failure::File(FileError::Failed), "length")),
            Err(_) => return Err(fail(Failure::Timeout, "read")),
        }
    } else {
        stream_body(chunks, size, scope, permit, log.clone(), trace.clone())
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::CONTENT_DISPOSITION, content_disposition(&name));
    Ok(response)
}

enum Piece {
    Data(Bytes),
    /// 長度相符且來源正常結束。
    Done,
}

/// 由獨立工作搬資料：即使瀏覽器停止讀取，也能立即丟棄來源通道。
///
/// 最後一塊要等來源正常結束且長度相符才交出；沒有 `Done` 就結束的 body
/// 以錯誤終止，因此截斷的檔案不會看似完成。
fn stream_body(
    source: mpsc::Receiver<Result<Bytes, FileError>>,
    size: u64,
    scope: Scope,
    permit: OwnedSemaphorePermit,
    log: Transfer,
    trace: FileTrace,
) -> Body {
    let (out, pieces) = mpsc::channel(1);
    let span = log.span.clone();
    tokio::spawn(
        async move {
            let _permit = permit;
            let mut received = 0;
            let end = tokio::select! {
                biased;
                _ = scope.ended() => None,
                end = pump(source, size, &out, &mut received) => Some(end),
                _ = out.closed() => Some(Pumped::ClientGone),
            };
            // 工作階段結束時外掛也會中斷來源；原因以工作階段為準。
            let end = end.filter(|end| *end == Pumped::Complete || !scope.is_ended());
            let abort = |reason| log.aborted("download", reason, received, size);
            match end {
                None => abort(scope.reason()),
                Some(Pumped::Complete) => log.completed("download", size),
                Some(Pumped::ClientGone) => abort("client-cancelled"),
                Some(Pumped::Idle) => abort("idle"),
                Some(Pumped::Source(FileError::Cancelled)) => abort("cancelled"),
                Some(Pumped::Source(error)) => report(
                    &log.span,
                    "download",
                    Failure::File(error),
                    Some(&trace),
                    "read",
                ),
                Some(Pumped::Length) => report(
                    &log.span,
                    "download",
                    Failure::File(FileError::Failed),
                    Some(&trace),
                    "length",
                ),
            }
        }
        .instrument(span),
    );
    Body::from_stream(futures_util::stream::unfold(
        Some(pieces),
        |pieces| async move {
            let mut pieces = pieces?;
            match pieces.recv().await {
                Some(Piece::Data(data)) => Some((Ok(data), Some(pieces))),
                Some(Piece::Done) => None,
                None => Some((Err(std::io::Error::other("download aborted")), None)),
            }
        },
    ))
}

/// How moving a download's data ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pumped {
    Complete,
    Source(FileError),
    /// More or fewer bytes than announced.
    Length,
    Idle,
    ClientGone,
}

async fn pump(
    mut source: mpsc::Receiver<Result<Bytes, FileError>>,
    size: u64,
    out: &mpsc::Sender<Piece>,
    total: &mut u64,
) -> Pumped {
    let mut held: Option<Bytes> = None;
    loop {
        let Ok(next) = timeout(IDLE_TIMEOUT, source.recv()).await else {
            return Pumped::Idle;
        };
        match next {
            Some(Ok(data)) if data.is_empty() => {}
            Some(Ok(data)) => {
                *total = total.saturating_add(data.len() as u64);
                if *total > size {
                    return Pumped::Length;
                }
                if let Some(previous) = held.replace(data) {
                    if out.send(Piece::Data(previous)).await.is_err() {
                        return Pumped::ClientGone;
                    }
                }
            }
            Some(Err(error)) => return Pumped::Source(error),
            None => break,
        }
    }
    if *total != size {
        return Pumped::Length;
    }
    if let Some(last) = held {
        if out.send(Piece::Data(last)).await.is_err() {
            return Pumped::ClientGone;
        }
    }
    // HTTP 層收滿 Content-Length 就可能丟棄 body，之後送不出 `Done` 不代表失敗。
    let _ = out.send(Piece::Done).await;
    Pumped::Complete
}

/// RFC 6266：ASCII 後備檔名加上 RFC 5987 的 UTF-8 `filename*`。
fn content_disposition(name: &str) -> HeaderValue {
    let mut clean: String = name
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if matches!(c, '/' | '\\') { '_' } else { c })
        .collect();
    if matches!(clean.as_str(), "" | "." | "..") {
        clean = "download".into();
    }
    let fallback: String = clean
        .chars()
        .map(|c| match c {
            '"' | '%' => '_',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    let mut encoded = String::new();
    for byte in clean.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    HeaderValue::from_str(&format!(
        "attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    path: String,
    size: u64,
    overwrite: bool,
}

async fn create(
    State(app): State<Arc<App>>,
    Path(sid): Path<String>,
    auth: AuthorizedSameOrigin,
    Json(request): Json<CreateRequest>,
) -> Result<Response, ApiError> {
    valid_path(&request.path)?;
    let login = Login::new(auth.cancel, auth.expires);
    let (session, scope) = app.files.usable(&sid, &login, &app.shutdown)?;
    let log = Transfer::new(app.files.next_transfer(), &session.span);
    let refuse = |error, step| {
        report(&log.span, "upload", Failure::File(error), None, step);
    };
    if request.size > app.files.max_bytes {
        refuse(FileError::TooLarge, "create");
        return Err(too_large().logged());
    }
    let permit = session.transfers.clone().try_acquire_owned().map_err(|_| {
        refuse(FileError::Busy, "create");
        busy()
    })?;
    // 提早回報同名；提交時仍由外掛最終把關。
    let path = request.path.clone();
    let looked = log.trace();
    match session
        .request(&scope, |reply| FileRequest::Stat {
            path,
            reply,
            trace: looked.clone(),
        })
        .await
    {
        // 資料夾不能被覆寫；`directory` 讓前端不要再詢問是否覆寫。
        Ok(entry) if entry.kind == FileKind::Directory => {
            refuse(FileError::Exists, "stat");
            let body = json!({"error": "同名的資料夾已存在，無法覆寫", "directory": true});
            return Ok((StatusCode::CONFLICT, Json(body)).into_response());
        }
        Ok(_) if !request.overwrite => {
            refuse(FileError::Exists, "stat");
            return Err(Failure::File(FileError::Exists).into());
        }
        Ok(_) | Err(Failure::File(FileError::NotFound)) => {}
        Err(failure) => {
            return Err(failed(&log.span, "upload", failure, Some(&looked), "stat"));
        }
    }
    let (chunks, chunk_receiver) = mpsc::channel(1);
    let (reply, answer) = oneshot::channel();
    let now = Instant::now();
    let trace = log.trace();
    let upload = Arc::new(Upload {
        log: log.clone(),
        trace: trace.clone(),
        sid,
        size: request.size,
        scope: scope.clone(),
        received: AtomicU64::new(0),
        open: tokio::sync::Mutex::new(Some(Open {
            chunks,
            reply: answer,
        })),
        committing: AtomicBool::new(false),
        result: watch::Sender::new(None),
        abort: CancellationToken::new(),
        finished: CancellationToken::new(),
        created: now,
        activity: Mutex::new((now, now)),
        chunk_requests: Arc::new(Semaphore::new(CHUNK_REQUESTS)),
        permit: Mutex::new(Some(permit)),
    });
    let id = random_token();
    let write = FileRequest::Write {
        path: request.path,
        overwrite: request.overwrite,
        chunks: chunk_receiver,
        reply,
        trace,
    };
    let fail = |failure| failed(&log.span, "upload", failure, None, "open");
    tokio::select! {
        biased;
        _ = scope.ended() => {
            log.aborted("upload", scope.reason(), 0, upload.size);
            return Err(ended());
        }
        sent = timeout(REQUEST_TIMEOUT, session.requests.send(write)) => sent
            .map_err(|_| fail(Failure::Timeout))?
            .map_err(|_| fail(Failure::Closed))?,
    }
    upload.touch_progress();
    app.files
        .insert_upload(id.clone(), upload.clone())
        .inspect_err(|_| refuse(FileError::Busy, "create"))?;
    tracing::info!(
        parent: &log.span,
        "upload started: bytes={} overwrite={}",
        upload.size,
        request.overwrite
    );
    let span = log.span.clone();
    tokio::spawn(supervise(app.files.clone(), id.clone(), upload).instrument(span));
    Ok((
        StatusCode::CREATED,
        Json(json!({"upload_id": id, "chunk_size": CHUNK_SIZE, "transfer": log.number})),
    )
        .into_response())
}

fn received_json(received: u64) -> Response {
    Json(json!({"received": received})).into_response()
}

fn offset_conflict(message: &'static str, received: u64) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"error": message, "received": received})),
    )
        .into_response()
}

fn chunk_offset(headers: &HeaderMap) -> Result<u64, ApiError> {
    headers
        .get("x-cracamole-offset")
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "缺少或無效的上傳位移"))
}

fn chunk_too_large() -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "上傳區塊超過上限")
}

/// 整塊收齊；每次收到資料都重新計算閒置時間。
async fn read_chunk(upload: &Upload, scope: &Scope, body: Body) -> Result<Bytes, ApiError> {
    let deadline = Instant::now() + PROGRESS_TIMEOUT;
    let mut stream = body.into_data_stream();
    let mut data = BytesMut::new();
    loop {
        let idle = (Instant::now() + IDLE_TIMEOUT).min(deadline);
        let next = tokio::select! {
            biased;
            _ = scope.ended() => return Err(ended()),
            _ = upload.abort.cancelled() => return Err(ended()),
            next = timeout_at(idle, stream.next()) => next
                .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "上傳區塊傳送逾時"))?,
        };
        let Some(piece) = next else {
            return Ok(data.freeze());
        };
        let piece =
            piece.map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "上傳區塊傳送中斷"))?;
        if piece.is_empty() {
            continue;
        }
        if data.len() + piece.len() > CHUNK_SIZE {
            return Err(chunk_too_large());
        }
        upload.touch_body();
        data.extend_from_slice(&piece);
    }
}

async fn chunk(
    State(app): State<Arc<App>>,
    Path((sid, id)): Path<(String, String)>,
    auth: AuthorizedSameOrigin,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let upload = app.files.upload(&sid, &id)?;
    let offset = chunk_offset(&headers)?;
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let refused = |step| {
        report(
            &upload.log.span,
            "upload",
            Failure::File(FileError::TooLarge),
            None,
            step,
        );
    };
    if declared.is_some_and(|length| length > CHUNK_SIZE as u64) {
        refused("receive-chunk");
        return Err(chunk_too_large().logged());
    }
    let mut scope = upload.scope.clone();
    scope.logins[1] = auth.cancel;
    let _slot = upload
        .chunk_requests
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())?;
    let data = read_chunk(&upload, &scope, body)
        .await
        .map_err(|error| match error.status {
            StatusCode::GATEWAY_TIMEOUT => {
                report(
                    &upload.log.span,
                    "upload",
                    Failure::Timeout,
                    None,
                    "receive-chunk",
                );
                error.logged()
            }
            StatusCode::BAD_REQUEST => {
                tracing::info!(parent: &upload.log.span, "upload chunk interrupted");
                error
            }
            StatusCode::PAYLOAD_TOO_LARGE => {
                refused("receive-chunk");
                error.logged()
            }
            _ => error,
        })?;

    let mut open = upload.open.lock().await;
    let received = upload.received();
    if let Some(Err(failure)) = upload.outcome() {
        return Err(ApiError::from(failure).logged());
    }
    if offset < received {
        return Ok(received_json(received));
    }
    if offset > received {
        return Ok(offset_conflict("上傳位移超前", received));
    }
    if data.is_empty() {
        return Ok(received_json(received));
    }
    let length = data.len() as u64;
    if length > upload.size - received {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "資料超過宣告的檔案大小",
        ));
    }
    let Some(channel) = open.as_ref().map(|open| open.chunks.clone()) else {
        return Err(ended());
    };
    let permit = tokio::select! {
        biased;
        _ = scope.ended() => return Err(ended()),
        _ = upload.abort.cancelled() => return Err(ended()),
        permit = timeout(FORWARD_TIMEOUT, channel.reserve()) => permit,
    };
    match permit {
        Ok(Ok(permit)) => {
            permit.send(WriteChunk::Data(data));
            upload.received.store(received + length, Ordering::SeqCst);
            upload.touch_progress();
            Ok(received_json(received + length))
        }
        Ok(Err(_)) => {
            // 外掛已放棄；回覆裡是原因。
            let failure = match open.take() {
                Some(mut gone) => match gone.reply.try_recv() {
                    Ok(Err(error)) => Failure::File(error),
                    _ => Failure::File(FileError::Failed),
                },
                None => Failure::Ended,
            };
            upload.finish(
                Err(failure),
                if matches!(
                    failure,
                    Failure::Ended | Failure::File(FileError::Cancelled)
                ) {
                    scope.reason()
                } else {
                    "write"
                },
            );
            Err(ApiError::from(failure).logged())
        }
        Err(_) => {
            upload.touch_body();
            Err(failed(
                &upload.log.span,
                "upload",
                Failure::Timeout,
                None,
                "forward",
            ))
        }
    }
}

async fn status(
    State(app): State<Arc<App>>,
    Path((sid, id)): Path<(String, String)>,
    _auth: AuthorizedSameOrigin,
) -> Result<Response, ApiError> {
    let upload = app.files.upload(&sid, &id)?;
    match upload.outcome() {
        Some(Err(failure)) => Err(ApiError::from(failure).logged()),
        _ => Ok(received_json(upload.received())),
    }
}

/// 提交獨立於 HTTP 請求執行，客戶端斷線也會完成並記下結果。
async fn commit(upload: Arc<Upload>, open: Open) {
    let Open { chunks, reply } = open;
    let exchange = async {
        // 送不出去代表外掛已放棄，原因在回覆裡。
        let _ = chunks.send(WriteChunk::Finish).await;
        match reply.await {
            Ok(Ok(written)) if written == upload.size => Ok(written),
            Ok(Ok(_)) => Err(Failure::File(FileError::Failed)),
            Ok(Err(error)) => Err(Failure::File(error)),
            Err(_) => Err(Failure::Closed),
        }
    };
    let (outcome, detail) = tokio::select! {
        biased;
        _ = upload.abort.cancelled() => (Err(Failure::Ended), upload.scope.reason()),
        _ = upload.scope.ended() => (Err(Failure::Ended), upload.scope.reason()),
        outcome = timeout(COMMIT_TIMEOUT, exchange) => match outcome {
            Ok(Err(Failure::File(FileError::Cancelled))) => {
                (Err(Failure::File(FileError::Cancelled)), upload.scope.reason())
            }
            Ok(outcome) => (outcome, "commit"),
            Err(_) => (Err(Failure::Timeout), "commit"),
        },
    };
    upload.finish(outcome, detail);
}

async fn complete(
    State(app): State<Arc<App>>,
    Path((sid, id)): Path<(String, String)>,
    auth: AuthorizedSameOrigin,
) -> Result<Response, ApiError> {
    let upload = app.files.upload(&sid, &id)?;
    let mut result = upload.result.subscribe();
    {
        let mut open = upload.open.lock().await;
        if open.is_some() {
            let received = upload.received();
            if received != upload.size {
                return Ok(offset_conflict("檔案尚未傳送完整", received));
            }
            upload.committing.store(true, Ordering::SeqCst);
            if let Some(open) = open.take() {
                let span = upload.log.span.clone();
                tokio::spawn(commit(upload.clone(), open).instrument(span));
            }
        } else if !upload.committing.load(Ordering::SeqCst) && upload.outcome().is_none() {
            return Err(ended());
        }
    }
    let outcome = tokio::select! {
        biased;
        outcome = result.wait_for(Option::is_some) => outcome.ok().and_then(|value| *value),
        _ = auth.cancel.cancelled() => None,
    };
    match outcome.unwrap_or(Err(Failure::Ended)) {
        Ok(size) => Ok((StatusCode::CREATED, Json(json!({"size": size}))).into_response()),
        // 失敗已由 `finish` 記錄。
        Err(failure) => Err(ApiError::from(failure).logged()),
    }
}

#[derive(Deserialize)]
struct AbortQuery {
    after: Option<String>,
}

async fn abort(
    State(app): State<Arc<App>>,
    Path((sid, id)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<AbortQuery>,
    _auth: AuthorizedSameOrigin,
) -> Result<StatusCode, ApiError> {
    // 只影響日誌用詞：頁面在上傳失敗後的清理不是使用者取消。
    let reason = match query.after.as_deref() {
        Some("failure") => "browser-gave-up",
        _ => "user-cancelled",
    };
    match app.files.upload(&sid, &id) {
        // 提交已經開始就無法撤回。
        Ok(upload) if upload.committing.load(Ordering::SeqCst) => {}
        Ok(upload) => {
            upload.discard(reason).await;
            locked(&app.files.uploads).remove(&id);
        }
        // 重複呼叫：只要工作階段還在就視為已中止。
        Err(_) => {
            app.files.session(&sid)?;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_file_bytes_defaults_to_two_gib_and_rejects_invalid_values() {
        assert_eq!(parse_max_file_bytes(None), Ok(2_147_483_648));
        assert_eq!(parse_max_file_bytes(Some("")), Ok(2_147_483_648));
        assert_eq!(parse_max_file_bytes(Some(" 1024 ")), Ok(1024));
        assert_eq!(
            parse_max_file_bytes(Some("18446744073709551615")),
            Ok(u64::MAX)
        );
        for invalid in ["0", "-1", "+5", "2G", "1.5", "abc", "18446744073709551616"] {
            let error = parse_max_file_bytes(Some(invalid)).unwrap_err();
            assert!(error.contains("CRACAMOLE_MAX_FILE_BYTES"), "{invalid}");
        }
    }

    #[test]
    fn content_disposition_encodes_hostile_names() {
        let header = |name: &str| content_disposition(name).to_str().unwrap().to_owned();
        assert_eq!(
            header("a b.txt"),
            "attachment; filename=\"a b.txt\"; filename*=UTF-8''a%20b.txt"
        );
        assert_eq!(
            header("a\"b\r\nSet-Cookie: x;.txt"),
            "attachment; filename=\"a_bSet-Cookie: x;.txt\"; \
             filename*=UTF-8''a%22bSet-Cookie%3A%20x%3B.txt"
        );
        assert_eq!(
            header("報告.pdf"),
            "attachment; filename=\"__.pdf\"; filename*=UTF-8''%E5%A0%B1%E5%91%8A.pdf"
        );
        assert_eq!(
            header("..\\x/y'%"),
            "attachment; filename=\".._x_y'_\"; filename*=UTF-8''.._x_y%27%25"
        );
        for empty in ["", "..", "\u{7}\n"] {
            assert!(header(empty).contains("filename=\"download\""));
        }
    }
}
