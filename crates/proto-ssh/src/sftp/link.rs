//! Opening the SFTP channel and translating SFTP results.

use crate::collector::close;
use guac_session::{FileError, FileTrace};
use russh::client::{self, Msg};
use russh::{Channel, ChannelMsg};
use russh_sftp::client::error::Error;
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::StatusCode;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Mutex};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

/// The whole wait of a request for the channel, the subsystem and the version exchange.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT_SECS: u64 = 30;
pub(super) const POSIX_RENAME: &str = "posix-rename@openssh.com";
/// The stages of opening a session, in order.
const STAGES: [&str; 3] = ["open-channel", "subsystem", "init"];

/// What went wrong, without the server's message: it may contain a path.
fn status_name(error: &Error) -> &'static str {
    match error {
        Error::Status(s) => match s.status_code {
            StatusCode::Ok => "Ok",
            StatusCode::Eof => "Eof",
            StatusCode::NoSuchFile => "NoSuchFile",
            StatusCode::PermissionDenied => "PermissionDenied",
            StatusCode::Failure => "Failure",
            StatusCode::BadMessage => "BadMessage",
            StatusCode::NoConnection => "NoConnection",
            StatusCode::ConnectionLost => "ConnectionLost",
            StatusCode::OpUnsupported => "OpUnsupported",
        },
        Error::Timeout => "Timeout",
        Error::Limited(_) => "Limited",
        Error::IO(_) => "IO",
        Error::UnexpectedPacket => "UnexpectedPacket",
        Error::UnexpectedBehavior(_) => "UnexpectedBehavior",
    }
}

/// One SFTP session.
pub(super) struct Conn {
    pub(super) raw: RawSftpSession,
    pub(super) posix_rename: bool,
    /// The stream broke; the next request opens a new channel.
    dead: AtomicBool,
}

impl Conn {
    /// Translate the result of `step`, noting a failure in `trace`.
    pub(super) fn check<T>(
        &self,
        trace: &FileTrace,
        step: &'static str,
        result: Result<T, Error>,
    ) -> Result<T, FileError> {
        result.map_err(|e| {
            let mapped = match &e {
                Error::Status(s) => match s.status_code {
                    StatusCode::NoSuchFile => FileError::NotFound,
                    StatusCode::PermissionDenied => FileError::Forbidden,
                    StatusCode::OpUnsupported
                    | StatusCode::NoConnection
                    | StatusCode::ConnectionLost => FileError::Unavailable,
                    _ => FileError::Failed,
                },
                Error::Timeout | Error::Limited(_) => FileError::Failed,
                Error::IO(_) | Error::UnexpectedPacket | Error::UnexpectedBehavior(_) => {
                    self.dead.store(true, Ordering::Relaxed);
                    FileError::Unavailable
                }
            };
            let status = status_name(&e);
            trace.fail(step, Some(status));
            tracing::debug!(parent: &trace.span, "SFTP request failed: step={step} error=\"{mapped}\" status={status}");
            mapped
        })
    }
}

pub(super) struct Link<H: client::Handler> {
    handle: Arc<client::Handle<H>>,
    stop: CancellationToken,
    current: Mutex<Option<Arc<Conn>>>,
    /// An opening is still unanswered. Only one may be outstanding, so that a server which never
    /// answers cannot make them accumulate.
    opening: Arc<AtomicBool>,
}

impl<H: client::Handler + 'static> Link<H> {
    pub(super) fn new(handle: Arc<client::Handle<H>>, stop: CancellationToken) -> Self {
        Self {
            handle,
            stop,
            current: Mutex::new(None),
            opening: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) async fn get(&self, trace: &FileTrace) -> Result<Arc<Conn>, FileError> {
        let mut current = self.current.lock().await;
        if let Some(conn) = current.as_ref() {
            if !conn.dead.load(Ordering::Relaxed) {
                return Ok(conn.clone());
            }
            *current = None;
        }
        if self.opening.swap(true, Ordering::SeqCst) {
            trace.fail(STAGES[0], Some("Pending"));
            return Err(FileError::Unavailable);
        }
        let (reply, answer) = oneshot::channel();
        let (handle, opening, stop) =
            (self.handle.clone(), self.opening.clone(), self.stop.clone());
        let stage = Arc::new(AtomicU8::new(0));
        let reached = stage.clone();
        // Its own task: an approval that arrives after the timeout still has to be closed.
        tokio::spawn(
            async move {
                tokio::select! {
                    _ = stop.cancelled() => {}
                    _ = establish(&handle, &reached, reply) => {}
                }
                opening.store(false, Ordering::SeqCst);
            }
            .in_current_span(),
        );
        match timeout(OPEN_TIMEOUT, answer).await {
            Ok(Ok(Ok(conn))) => {
                *current = Some(conn.clone());
                Ok(conn)
            }
            outcome => {
                let status = match outcome {
                    Ok(Ok(Err(status))) => status,
                    Ok(_) => "Closed",
                    Err(_) => "Timeout",
                };
                let step = STAGES[usize::from(stage.load(Ordering::SeqCst))];
                trace.fail(step, Some(status));
                tracing::debug!("SFTP is unavailable: step={step} status={status}");
                Err(FileError::Unavailable)
            }
        }
    }
}

async fn subsystem_accepted(channel: &mut Channel<Msg>) -> bool {
    if channel.request_subsystem(true, "sftp").await.is_err() {
        return false;
    }
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return true,
            Some(ChannelMsg::Failure | ChannelMsg::Close) | None => return false,
            Some(_) => {}
        }
    }
}

async fn establish<H: client::Handler>(
    handle: &client::Handle<H>,
    stage: &AtomicU8,
    reply: oneshot::Sender<Result<Arc<Conn>, &'static str>>,
) {
    let Ok(mut channel) = handle.channel_open_session().await else {
        let _ = reply.send(Err("Refused"));
        return;
    };
    stage.store(1, Ordering::SeqCst);
    let accepted = if reply.is_closed() {
        Ok(false)
    } else {
        timeout(OPEN_TIMEOUT, subsystem_accepted(&mut channel)).await
    };
    if !matches!(accepted, Ok(true)) {
        close(channel).await;
        let _ = reply.send(Err(if accepted.is_ok() {
            "Refused"
        } else {
            "Timeout"
        }));
        return;
    }
    stage.store(2, Ordering::SeqCst);
    // Dropping the session (on any failure below, or a requester that gave up) closes the channel.
    let raw = RawSftpSession::new(channel.into_stream());
    raw.set_timeout(REQUEST_TIMEOUT_SECS);
    let conn = match timeout(OPEN_TIMEOUT, raw.init()).await {
        Ok(Ok(version)) => Ok(Arc::new(Conn {
            posix_rename: version.extensions.contains_key(POSIX_RENAME),
            raw,
            dead: AtomicBool::new(false),
        })),
        Ok(Err(e)) => Err(status_name(&e)),
        Err(_) => Err("Timeout"),
    };
    let _ = reply.send(conn);
}
