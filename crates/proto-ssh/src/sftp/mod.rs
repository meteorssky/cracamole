//! File exchange over SFTP: answers [`FileRequest`]s on a second channel of the already
//! authenticated SSH connection, opened when the first request arrives.
//!
//! The service is its own task, so it outlives the terminal long enough to remove unfinished
//! uploads before the connection is closed (at most [`CLEANUP_LIMIT`]).
//!
//! Memory is bounded independently of file size. Each of the [`MAX_TRANSFERS`] transfers holds at
//! most [`IN_FLIGHT`] requests of [`CHUNK`] bytes; a download additionally queues
//! [`DOWNLOAD_QUEUE`] chunks, an upload the one [`WriteChunk`](guac_session::WriteChunk) being
//! split up.
//!
//! Nothing here may log a path or a message from the server.

mod browse;
mod link;
mod path;
mod transfer;

use guac_session::{FileError, FileRequest, FileTrace, Params};
use russh::client;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Semaphore};
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;
use tracing::Instrument;

/// Bytes per SFTP read or write; every server must accept this much.
const CHUNK: usize = 32 * 1024;
/// Outstanding reads or writes of one transfer.
const IN_FLIGHT: usize = 8;
/// Downloaded chunks waiting for the requester.
const DOWNLOAD_QUEUE: usize = 4;
const MAX_TRANSFERS: usize = 4;
/// Concurrent listings and stats, which transfers never block.
const MAX_BROWSING: usize = 8;
/// How long the end of the session waits for transfers to clean up.
const CLEANUP_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub(crate) struct Options {
    enabled: bool,
    root: Option<String>,
    can_download: bool,
    can_upload: bool,
}

impl Options {
    pub(crate) fn from_params(p: &Params) -> Self {
        Self {
            enabled: p.get_bool("enable-sftp"),
            root: p.get("sftp-root-directory").map(str::to_string),
            can_download: !p.get_bool("sftp-disable-download"),
            can_upload: !p.get_bool("sftp-disable-upload") && !p.get_bool("read-only"),
        }
    }
}

/// The session's side of a running (or never started) service.
#[derive(Clone, Default)]
pub(crate) struct Shutdown {
    stop: CancellationToken,
    service: TaskTracker,
}

impl Shutdown {
    /// Cancel every transfer and wait, briefly, until they have cleaned up. Returns at once
    /// when the service never started or has nothing to clean up.
    pub(crate) async fn stop_and_wait(&self) {
        self.stop.cancel();
        self.service.close();
        let _ = timeout(CLEANUP_LIMIT, self.service.wait()).await;
    }

    /// Stops the service even if the owner is aborted.
    pub(crate) fn guard(&self) -> DropGuard {
        self.stop.clone().drop_guard()
    }
}

/// A service waiting for the SSH connection. Dropping it closes the request channel.
pub(crate) struct Pending {
    files: mpsc::Receiver<FileRequest>,
    options: Options,
    shutdown: Shutdown,
}

/// `None` when this connection offers no files, in which case the receiver is dropped here.
pub(crate) fn prepare(
    files: Option<mpsc::Receiver<FileRequest>>,
    options: Options,
) -> (Option<Pending>, Shutdown) {
    let shutdown = Shutdown::default();
    let pending = files.filter(|_| options.enabled).map(|files| Pending {
        files,
        options,
        shutdown: shutdown.clone(),
    });
    (pending, shutdown)
}

struct Service<H: client::Handler> {
    link: link::Link<H>,
    options: Options,
    stop: CancellationToken,
}

impl<H: client::Handler + 'static> Service<H> {
    /// The SFTP session, unless the SSH session ends first.
    async fn conn(&self, trace: &FileTrace) -> Result<Arc<link::Conn>, FileError> {
        self.or_stop(self.link.get(trace)).await
    }

    /// Give up on work that has no side effects on the server when the session ends.
    async fn or_stop<T>(
        &self,
        work: impl std::future::Future<Output = Result<T, FileError>>,
    ) -> Result<T, FileError> {
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(FileError::Cancelled),
            r = work => r,
        }
    }
}

impl Pending {
    /// Serve requests over `handle`, in a task that is not aborted with the caller.
    pub(crate) fn start<H: client::Handler + 'static>(self, handle: Arc<client::Handle<H>>) {
        let service = self.shutdown.service.clone();
        service.spawn(self.run(handle).in_current_span());
    }

    async fn run<H: client::Handler + 'static>(self, handle: Arc<client::Handle<H>>) {
        let Pending {
            mut files,
            options,
            shutdown: Shutdown { stop, .. },
        } = self;
        let service = Arc::new(Service {
            link: link::Link::new(handle, stop.clone()),
            options,
            stop: stop.clone(),
        });
        let transfers = Arc::new(Semaphore::new(MAX_TRANSFERS));
        let browsing = Arc::new(Semaphore::new(MAX_BROWSING));
        let tracker = TaskTracker::new();
        let mut open = true;
        loop {
            let request = tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                request = files.recv(), if open => request,
            };
            // Transfers already accepted carry on when the requester goes away.
            let Some(request) = request else {
                open = false;
                continue;
            };
            let service = service.clone();
            // Each request is logged in the requester's span for it.
            match request {
                FileRequest::List { path, reply, trace } => {
                    match browsing.clone().try_acquire_owned() {
                        Ok(permit) => {
                            let span = trace.span.clone();
                            tokio::spawn(
                                async move {
                                    let result = browse::list(&service, path, &reply, &trace).await;
                                    drop(permit);
                                    let _ = reply.send(result);
                                }
                                .instrument(span),
                            );
                        }
                        Err(_) => {
                            trace.fail("queue", None);
                            let _ = reply.send(Err(FileError::Busy));
                        }
                    }
                }
                FileRequest::Stat { path, reply, trace } => {
                    match browsing.clone().try_acquire_owned() {
                        Ok(permit) => {
                            let span = trace.span.clone();
                            tokio::spawn(
                                async move {
                                    let result = browse::stat(&service, path, &trace).await;
                                    drop(permit);
                                    let _ = reply.send(result);
                                }
                                .instrument(span),
                            );
                        }
                        Err(_) => {
                            trace.fail("queue", None);
                            let _ = reply.send(Err(FileError::Busy));
                        }
                    }
                }
                FileRequest::Read { path, reply, trace } => {
                    match transfers.clone().try_acquire_owned() {
                        Ok(permit) => {
                            let span = trace.span.clone();
                            tracker.spawn(
                                transfer::read(service, path, reply, permit, trace)
                                    .instrument(span),
                            );
                        }
                        Err(_) => {
                            trace.fail("queue", None);
                            let _ = reply.send(Err(FileError::Busy));
                        }
                    }
                }
                FileRequest::Write {
                    path,
                    overwrite,
                    chunks,
                    reply,
                    trace,
                } => match transfers.clone().try_acquire_owned() {
                    Ok(permit) => {
                        let span = trace.span.clone();
                        tracker.spawn(
                            transfer::write(service, path, overwrite, chunks, reply, permit, trace)
                                .instrument(span),
                        );
                    }
                    Err(_) => {
                        trace.fail("queue", None);
                        let _ = reply.send(Err(FileError::Busy));
                        drop(chunks);
                    }
                },
            }
        }
        // Whatever is still queued fails now.
        drop(files);
        tracker.close();
        let _ = timeout(CLEANUP_LIMIT, tracker.wait()).await;
    }
}
