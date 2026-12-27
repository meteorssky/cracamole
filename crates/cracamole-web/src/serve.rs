//! HTTP 服務迴圈：取代 `axum::serve`，加上連線逾時與數量上限。
//!
//! 只服務 HTTP/1（本服務沒有啟用 HTTP/2）。`hyper-util` 的 `auto::Builder` 在判斷版本、
//! 讀取前幾個位元組時不受任何逾時限制，因此這裡直接用 hyper 的 HTTP/1 builder。
//!
//! `header_read_timeout` 從 hyper 開始等待一個請求時起算：新連線，以及回應完成後的
//! 閒置 keep-alive，因此它同時是閒置連線的時限。

use crate::{limit::source_key, ApiError};
use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, FromRequest, Request},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Router,
};
use hyper::{server::conn::http1, service::Service as _};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    collections::HashMap,
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    pin::{pin, Pin},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::watch,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// 讀完一個請求標頭的時限，也是閒置 keep-alive 連線的時限。
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// 未登入可達的請求內容，整段讀完的時限。
pub const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// 同時開啟的連線上限（含升級後的 WebSocket）。
pub const MAX_CONNECTIONS: usize = 512;
/// 單一直連來源的連線上限；受信任代理不受此限。
pub const MAX_CONNECTIONS_PER_IP: usize = 128;
/// 超過上限的警告最短間隔；期間內的次數併入下一行。
const LOG_INTERVAL: Duration = Duration::from_secs(60);

/// 服務迴圈的時限與上限。正式執行用 [`Default`]，測試可縮小。
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub header_read_timeout: Duration,
    pub body_read_timeout: Duration,
    pub max_connections: usize,
    pub max_connections_per_ip: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            header_read_timeout: HEADER_READ_TIMEOUT,
            body_read_timeout: BODY_READ_TIMEOUT,
            max_connections: MAX_CONNECTIONS,
            max_connections_per_ip: MAX_CONNECTIONS_PER_IP,
        }
    }
}

/// 服務迴圈放進每個請求的內容讀取時限，供 [`limit_body_read`] 使用。
#[derive(Clone, Copy)]
struct BodyReadTimeout(Duration);

/// 未登入可達且會讀取內容的路由掛上這一層：先在時限內收齊內容，逾時回 408 並關閉連線。
pub(crate) async fn limit_body_read(request: Request, next: Next) -> Response {
    let limit = request
        .extensions()
        .get::<BodyReadTimeout>()
        .map_or(BODY_READ_TIMEOUT, |limit| limit.0);
    let (parts, body) = request.into_parts();
    // 用 axum 的 `Bytes` 擷取器收內容，大小上限與錯誤回應和 handler 自己讀取時相同。
    let read = Bytes::from_request(Request::from_parts(parts.clone(), body), &());
    let data = match tokio::time::timeout(limit, read).await {
        Ok(Ok(data)) => data,
        Ok(Err(rejection)) => return rejection.into_response(),
        Err(_) => {
            tracing::debug!("request body not received within {limit:?}");
            let mut response =
                ApiError::new(StatusCode::REQUEST_TIMEOUT, "請求內容傳送逾時").into_response();
            response
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
            return response;
        }
    };
    next.run(Request::from_parts(parts, Body::from(data))).await
}

/// 目前開啟的連線數。
#[derive(Default)]
struct Open {
    total: usize,
    /// 只記未受信任的來源，歸零即移除，因此筆數不超過全域上限。
    sources: HashMap<IpAddr, usize>,
}

struct Connections {
    open: Mutex<Open>,
    trusted: Vec<IpAddr>,
    max: usize,
    max_per_ip: usize,
    /// 上次寫警告的時間，以及之後略過的次數。
    logged: Mutex<(Option<Instant>, u64)>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Refused {
    Total,
    Source,
}

/// 一條連線佔用的額度；丟棄即歸還。
struct Permit {
    connections: Arc<Connections>,
    source: Option<IpAddr>,
}

impl Connections {
    fn new(trusted: Vec<IpAddr>, limits: &Limits) -> Arc<Self> {
        Arc::new(Self {
            open: Default::default(),
            trusted: trusted.iter().map(IpAddr::to_canonical).collect(),
            max: limits.max_connections,
            max_per_ip: limits.max_connections_per_ip,
            logged: Default::default(),
        })
    }

    fn open(&self) -> std::sync::MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn admit(self: &Arc<Self>, peer: IpAddr) -> Result<Permit, Refused> {
        let source =
            (!self.trusted.contains(&peer.to_canonical())).then(|| source_key(peer.to_canonical()));
        let mut open = self.open();
        if open.total >= self.max {
            return Err(Refused::Total);
        }
        if let Some(source) = source {
            let count = open.sources.get(&source).copied().unwrap_or(0);
            if count >= self.max_per_ip {
                return Err(Refused::Source);
            }
            open.sources.insert(source, count + 1);
        }
        open.total += 1;
        Ok(Permit {
            connections: self.clone(),
            source,
        })
    }

    /// 這次拒絕是否要寫日誌；要寫時回傳之前略過的次數。
    fn should_log(&self, now: Instant) -> Option<u64> {
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        if logged.0.is_some_and(|last| now - last < LOG_INTERVAL) {
            logged.1 = logged.1.saturating_add(1);
            return None;
        }
        let suppressed = logged.1;
        *logged = (Some(now), 0);
        Some(suppressed)
    }

    fn warn_refused(&self, peer: IpAddr, refused: Refused) {
        let Some(suppressed) = self.should_log(Instant::now()) else {
            return;
        };
        match refused {
            Refused::Total => tracing::warn!(
                "已達同時連線上限 {}，關閉來自 {peer} 的新連線（先前另略過 {suppressed} 次警告）",
                self.max
            ),
            Refused::Source => tracing::warn!(
                "來源 {peer} 已達單一來源連線上限 {}，關閉新連線；若它是反向代理，請設入 CRACAMOLE_TRUSTED_PROXIES（先前另略過 {suppressed} 次警告）",
                self.max_per_ip
            ),
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut open = self.connections.open();
        open.total -= 1;
        if let Some(source) = self.source {
            if let Some(count) = open.sources.get_mut(&source) {
                *count -= 1;
                if *count == 0 {
                    open.sources.remove(&source);
                }
            }
        }
    }
}

/// 帶著額度的 socket：額度跟著 I/O 走，升級成 WebSocket 後仍佔用，socket 丟棄時才歸還。
struct Counted {
    // 欄位依宣告順序丟棄：先關閉 socket，再歸還額度。
    stream: TcpStream,
    _permit: Permit,
    /// 是否收過任何資料。
    received: Arc<AtomicBool>,
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.received.store(true, Ordering::Relaxed);
        }
        result
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// 與 `axum::serve` 相同：單一連線的錯誤直接忽略；其他錯誤（例如檔案描述元耗盡）
/// 記錄後等一秒再試。
async fn accept<T, F>(mut next: impl FnMut() -> F) -> T
where
    F: Future<Output = io::Result<T>>,
{
    loop {
        match next().await {
            Ok(accepted) => return accepted,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                ) => {}
            Err(error) => {
                tracing::error!("accept error: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// 服務 `app` 直到 `shutdown` 取消，之後停止 accept 並等進行中的請求完成。
/// 升級後的 WebSocket 由各自的工作收尾，這裡不等。
///
/// 請求帶有 `ConnectInfo<SocketAddr>`。`trusted` 中的 peer 不受單一來源上限限制。
pub async fn serve(
    listener: TcpListener,
    app: Router,
    trusted: Vec<IpAddr>,
    limits: Limits,
    shutdown: CancellationToken,
) {
    let connections = Connections::new(trusted, &limits);
    let (closed, open) = watch::channel(());
    loop {
        let (stream, peer): (TcpStream, SocketAddr) = tokio::select! {
            accepted = accept(|| listener.accept()) => accepted,
            _ = shutdown.cancelled() => break,
        };
        let permit = match connections.admit(peer.ip()) {
            Ok(permit) => permit,
            Err(refused) => {
                drop(stream);
                connections.warn_refused(peer.ip(), refused);
                continue;
            }
        };
        let received = Arc::new(AtomicBool::new(false));
        let io = TokioIo::new(Counted {
            stream,
            _permit: permit,
            received: received.clone(),
        });
        let router = TowerToHyperService::new(app.clone());
        let body_timeout = BodyReadTimeout(limits.body_read_timeout);
        let service = hyper::service::service_fn(
            move |mut request: hyper::Request<hyper::body::Incoming>| {
                request.extensions_mut().insert(ConnectInfo(peer));
                request.extensions_mut().insert(body_timeout);
                router.call(request.map(Body::new))
            },
        );
        let shutdown = shutdown.clone();
        let open = open.clone();
        tokio::spawn(async move {
            let mut builder = http1::Builder::new();
            builder
                .timer(TokioTimer::new())
                .header_read_timeout(limits.header_read_timeout);
            let mut connection = pin!(builder.serve_connection(io, service).with_upgrades());
            let mut stopping = false;
            loop {
                tokio::select! {
                    result = connection.as_mut() => {
                        if let Err(error) = result {
                            tracing::trace!("failed to serve connection: {error:#}");
                        }
                        break;
                    }
                    _ = shutdown.cancelled(), if !stopping => {
                        // 一個位元組都沒送的連線（例如瀏覽器預先建立的）沒有請求可完成。
                        if !received.load(Ordering::Relaxed) {
                            break;
                        }
                        stopping = true;
                        connection.as_mut().graceful_shutdown();
                    }
                }
            }
            drop(open);
        });
    }
    drop(listener);
    drop(open);
    closed.closed().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }
    fn connections(trusted: &[&str], max: usize, per_ip: usize) -> Arc<Connections> {
        Connections::new(
            trusted.iter().map(|text| ip(text)).collect(),
            &Limits {
                max_connections: max,
                max_connections_per_ip: per_ip,
                ..Limits::default()
            },
        )
    }

    #[test]
    fn production_limits_are_the_documented_constants() {
        let limits = Limits::default();
        assert_eq!(limits.header_read_timeout, Duration::from_secs(10));
        assert_eq!(limits.body_read_timeout, Duration::from_secs(10));
        assert_eq!(limits.max_connections, 512);
        assert_eq!(limits.max_connections_per_ip, 128);
    }

    #[test]
    fn sources_share_quota_by_the_login_limiter_key_and_release_it() {
        let connections = connections(&[], 10, 1);
        let v6 = connections.admit(ip("2001:db8::1")).ok().unwrap();
        assert_eq!(
            connections.admit(ip("2001:db8::ffff")).err(),
            Some(Refused::Source)
        );
        let other = connections.admit(ip("2001:db8:0:1::1")).ok().unwrap();
        let v4 = connections.admit(ip("192.0.2.1")).ok().unwrap();
        assert_eq!(
            connections.admit(ip("::ffff:192.0.2.1")).err(),
            Some(Refused::Source)
        );
        drop((v6, other, v4));
        let open = connections.open();
        assert_eq!(open.total, 0);
        assert!(open.sources.is_empty());
    }

    #[test]
    fn trusted_peers_skip_only_the_per_source_limit() {
        let connections = connections(&["192.0.2.1"], 3, 1);
        let held: Vec<_> = ["192.0.2.1", "::ffff:192.0.2.1", "192.0.2.1"]
            .into_iter()
            .map(|peer| connections.admit(ip(peer)).ok().unwrap())
            .collect();
        assert_eq!(
            connections.admit(ip("192.0.2.1")).err(),
            Some(Refused::Total)
        );
        drop(held);
        assert_eq!(connections.open().total, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn refusal_warnings_are_limited_to_one_per_interval() {
        let connections = connections(&[], 1, 1);
        let start = Instant::now();
        assert_eq!(connections.should_log(start), Some(0));
        assert_eq!(connections.should_log(start), None);
        assert_eq!(connections.should_log(start + LOG_INTERVAL / 2), None);
        assert_eq!(connections.should_log(start + LOG_INTERVAL), Some(2));
    }

    /// 依序回傳 `errors`，之後成功；回傳呼叫次數與經過時間。
    async fn accept_after(errors: &[io::ErrorKind]) -> (usize, Duration) {
        let mut calls = 0;
        let start = Instant::now();
        accept(|| {
            let result = match errors.get(calls) {
                Some(kind) => Err(io::Error::from(*kind)),
                None => Ok(()),
            };
            calls += 1;
            std::future::ready(result)
        })
        .await;
        (calls, start.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn accept_ignores_connection_errors_and_waits_after_others() {
        use io::ErrorKind::*;
        let (calls, waited) =
            accept_after(&[ConnectionRefused, ConnectionAborted, ConnectionReset]).await;
        assert_eq!((calls, waited), (4, Duration::ZERO));
        // 資源耗盡（EMFILE 等）沒有專屬的 kind，一律等一秒。
        let (calls, waited) = accept_after(&[Other, OutOfMemory]).await;
        assert_eq!((calls, waited), (3, Duration::from_secs(2)));
    }
}
