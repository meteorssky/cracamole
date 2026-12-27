use cracamole_web::WebConfig;
use std::{
    future::IntoFuture, net::SocketAddr, path::PathBuf, process::ExitCode, sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// 工作階段結束後，等待其餘 HTTP 連線完成的上限；須留在容器預設的 10 秒停止寬限內。
const HTTP_DRAIN: Duration = Duration::from_secs(2);

#[tokio::main]
async fn main() -> ExitCode {
    let value = std::env::var_os("LOG_LEVEL").map(|value| value.to_string_lossy().into_owned());
    let Some(level) = guacd::config::LogLevel::from_env_value(value.as_deref()) else {
        eprintln!("Invalid LOG_LEVEL");
        return ExitCode::FAILURE;
    };
    guacd::logging::init_web(level);
    match run(level).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(level: guacd::config::LogLevel) -> Result<(), String> {
    let password = std::env::var("CRACAMOLE_ADMIN_PASSWORD")
        .map_err(|_| "請設定 CRACAMOLE_ADMIN_PASSWORD（至少 12 個字元）".to_string())?;
    let address: SocketAddr = std::env::var("CRACAMOLE_HTTP_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()
        .map_err(|_| "CRACAMOLE_HTTP_BIND 無效".to_string())?;
    // The WebRTC switch and TURN relay (CRACAMOLE_WEBRTC, CRACAMOLE_TURN_*):
    // parsed once per process; a half-configured TURN fails the startup with
    // the exact variables to fix.
    let webrtc = cracamole_web::WebRtcConfig::from_env()?;
    let max_file_bytes = match std::env::var_os("CRACAMOLE_MAX_FILE_BYTES") {
        // 非 UTF-8 的值同樣視為無效。
        Some(value) => cracamole_web::parse_max_file_bytes(Some(&value.to_string_lossy()))?,
        None => cracamole_web::DEFAULT_MAX_FILE_BYTES,
    };
    let trusted_proxies = cracamole_web::parse_trusted_proxies(
        &std::env::var("CRACAMOLE_TRUSTED_PROXIES").unwrap_or_default(),
    )?;
    let allowed_hosts = cracamole_web::parse_allowed_hosts(
        // 非 UTF-8 的值同樣視為無效。
        &std::env::var_os("CRACAMOLE_ALLOWED_HOSTS")
            .unwrap_or_default()
            .to_string_lossy(),
    )?;
    // The effective settings, none of them secret.
    let settings = format!(
        "log_level={} webrtc={} max_file_bytes={max_file_bytes} trusted_proxies={} allowed_hosts={}",
        guacd::logging::level_name(&level.tracing_level()),
        if webrtc.enabled { "on" } else { "off" },
        if trusted_proxies.is_empty() {
            "none"
        } else {
            "set"
        },
        if allowed_hosts.is_empty() {
            "default"
        } else {
            "set"
        },
    );
    let shutdown = CancellationToken::new();
    // The daemon lives in this process and is reached over in-memory pipes: it has no
    // authentication, so it must not be reachable through any socket.
    let (daemon, incoming) = tokio::sync::mpsc::channel(8);
    let app = cracamole_web::router(WebConfig {
        username: std::env::var("CRACAMOLE_ADMIN_USERNAME").unwrap_or_else(|_| "admin".into()),
        password,
        data_dir: PathBuf::from(
            std::env::var_os("CRACAMOLE_DATA_DIR").unwrap_or_else(|| "data".into()),
        ),
        secure_cookie: std::env::var("CRACAMOLE_SECURE_COOKIE").is_ok_and(|s| s == "true"),
        trusted_proxies,
        allowed_hosts,
        backend: cracamole_web::BackendLink::Memory(daemon),
        shutdown: shutdown.clone(),
        // Phase 3 Stage 0d: one media registry per process, shared by the
        // tunnel and the signaling endpoint.
        media_registry: Arc::new(cracamole_web::media::MediaRegistry::default()),
        webrtc,
        max_file_bytes,
    })
    .await?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(
        "cracamole web {} listening on {}: {settings}",
        env!("CARGO_PKG_VERSION"),
        listener.local_addr().map_err(|e| e.to_string())?
    );
    tokio::task::spawn_blocking(guac_terminal::FontSet::warm_up);
    let mut backend_task = tokio::spawn(guacd::serve_streams(
        incoming,
        Arc::new(guacd::Registry::builtin()),
        guacd::ServerConfig::default(),
        shutdown.clone(),
    ));
    let signal = shutdown.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM handler");
            tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        signal.cancel();
    });
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown({
        let shutdown = shutdown.clone();
        async move { shutdown.cancelled().await }
    })
    .into_future();
    tokio::pin!(server);
    tokio::select! {
        result=&mut server => {shutdown.cancel();result.map_err(|e|e.to_string())?;}
        result=&mut backend_task => {
            let normal=shutdown.is_cancelled();shutdown.cancel();
            // 未結束的連線（例如標頭只送一半）不受 graceful shutdown 控制，不得無限期等待。
            match tokio::time::timeout(HTTP_DRAIN, &mut server).await {
                Ok(result) => result.map_err(|e| e.to_string())?,
                Err(_) => tracing::warn!("open HTTP connections did not finish within {HTTP_DRAIN:?}; exiting"),
            }
            return if normal {Ok(())} else {Err(format!("private daemon stopped: {result:?}"))};
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(8), backend_task).await;
    Ok(())
}
