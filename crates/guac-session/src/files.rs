//! In-process file service between a front end and a protocol plugin.
//!
//! File contents never travel on the Guacamole instruction stream. A front end
//! that runs the daemon in the same process keeps the `mpsc::Sender<FileRequest>`
//! and hands the receiver to the session through [`SessionLinks::files`]; a
//! plugin that answers requests returns `true` from
//! [`ProtocolPlugin::handles_files`](crate::ProtocolPlugin::handles_files) and
//! takes the receiver with [`SessionCtx::take_files`](crate::SessionCtx::take_files).
//!
//! # Closed channel
//!
//! A requester never waits on a session that cannot answer. Once the request
//! receiver is gone (the plugin does not handle files, dropped the receiver,
//! panicked, or the session ended or was cancelled) `send` fails, and the reply
//! of every request still queued resolves to `RecvError`. Requesters must treat
//! both as "file service closed".
//!
//! # Cancellation and abort
//!
//! * Any request: dropping the reply receiver means nobody wants the answer.
//!   A plugin can watch `reply.closed()` to give up on slow work.
//! * [`FileRequest::Read`]: dropping [`FileRead::chunks`] cancels the download.
//!   The plugin sees its `send` fail (or `closed()` resolve) and stops.
//! * [`FileRequest::Write`]: only [`WriteChunk::Finish`] completes an upload.
//!   A chunk channel that closes without it is an abort, and the plugin must
//!   leave no finished file behind. A plugin that gives up first drops the
//!   chunk receiver, so the requester's next `send` fails.
//! * Session end: the request channel closes, but transfers already accepted
//!   belong to the plugin. Work it spawns must stop on
//!   [`SessionTx::cancelled`](crate::SessionTx::cancelled).
//!
//! # Backpressure
//!
//! Every channel here is bounded and both sides use `send().await`, so a slow
//! reader slows the source down instead of buffering a file in memory. A plugin
//! must not stop receiving requests while one transfer is stalled.

use bytes::Bytes;
use std::fmt;
use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc, oneshot};
use tracing::Span;

/// Where a file operation failed, for the log. Never holds a path or a server message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFailure {
    /// A fixed word such as `open`, `write` or `rename`.
    pub step: &'static str,
    /// The SFTP status name or the kind of transport error.
    pub status: Option<&'static str>,
}

/// Travels with a [`FileRequest`]: the span its work is logged in, and the note a plugin leaves
/// about the step that failed, so that the requester can log the failure once.
#[derive(Debug, Clone)]
pub struct FileTrace {
    pub span: Span,
    failure: Arc<OnceLock<FileFailure>>,
}

impl FileTrace {
    pub fn new(span: Span) -> Self {
        Self {
            span,
            failure: Arc::default(),
        }
    }

    /// Keep the first failure; clearing up afterwards must not replace it.
    pub fn fail(&self, step: &'static str, status: Option<&'static str>) {
        let _ = self.failure.set(FileFailure { step, status });
    }

    pub fn failure(&self) -> Option<FileFailure> {
        self.failure.get().copied()
    }
}

impl Default for FileTrace {
    fn default() -> Self {
        Self::new(Span::current())
    }
}

/// Optional in-process channels of one session. A TCP daemon has none.
#[derive(Debug, Default)]
pub struct SessionLinks {
    /// H.264 access units, daemon to front end (see `SessionTx::send_media`).
    pub media: Option<mpsc::Sender<Bytes>>,
    /// File requests, front end to plugin.
    pub files: Option<mpsc::Receiver<FileRequest>>,
    /// The front end's span for this session, so that both sides log the same identity. The
    /// daemon records the session code in its `sid` field.
    pub span: Option<Span>,
}

impl From<Option<mpsc::Sender<Bytes>>> for SessionLinks {
    fn from(media: Option<mpsc::Sender<Bytes>>) -> Self {
        Self {
            media,
            ..Self::default()
        }
    }
}

/// Where the outcome of a [`FileRequest`] goes.
pub type FileReply<T> = oneshot::Sender<Result<T, FileError>>;

/// One operation on the remote file system.
///
/// `Debug` omits paths so that a logged request cannot leak them.
pub enum FileRequest {
    /// List a directory; `None` is the starting directory.
    List {
        path: Option<String>,
        reply: FileReply<Listing>,
        trace: FileTrace,
    },
    Stat {
        path: String,
        reply: FileReply<FileEntry>,
        trace: FileTrace,
    },
    /// Download. The reply arrives once the file is open; data follows on
    /// [`FileRead::chunks`].
    Read {
        path: String,
        reply: FileReply<FileRead>,
        trace: FileTrace,
    },
    /// Upload. The reply is the number of bytes written, sent after
    /// [`WriteChunk::Finish`] has been processed (or earlier on failure).
    Write {
        path: String,
        overwrite: bool,
        chunks: mpsc::Receiver<WriteChunk>,
        reply: FileReply<u64>,
        trace: FileTrace,
    },
}

impl fmt::Debug for FileRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::List { .. } => "FileRequest::List",
            Self::Stat { .. } => "FileRequest::Stat",
            Self::Read { .. } => "FileRequest::Read",
            Self::Write { .. } => "FileRequest::Write",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The directory that was listed.
    pub path: String,
    pub entries: Vec<FileEntry>,
    /// The directory holds more entries than were returned.
    pub truncated: bool,
    pub can_upload: bool,
    pub can_download: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    /// For a symbolic link, the kind of its target.
    pub kind: FileKind,
    pub size: Option<u64>,
    /// Unix time in seconds.
    pub modified: Option<u64>,
    /// `false` when `name` cannot make the round trip back to the server
    /// (non-UTF-8 bytes were replaced, or it contains `/` or NUL).
    pub operable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    File,
    Directory,
    Other,
}

/// An open download.
#[derive(Debug)]
pub struct FileRead {
    pub name: String,
    pub size: Option<u64>,
    /// File data in order. An `Err` item ends a failed transfer. A closed
    /// channel is the end of the data, so when `size` is known the requester
    /// should check that it received that many bytes.
    pub chunks: mpsc::Receiver<Result<Bytes, FileError>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteChunk {
    Data(Bytes),
    /// All data has been sent; commit the file.
    Finish,
}

/// Why a file operation failed. Deliberately carries no remote path or
/// server message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FileError {
    #[error("not found")]
    NotFound,
    #[error("forbidden")]
    Forbidden,
    #[error("already exists")]
    Exists,
    #[error("too large")]
    TooLarge,
    #[error("invalid request")]
    Invalid,
    #[error("too many transfers")]
    Busy,
    #[error("file service unavailable")]
    Unavailable,
    #[error("cancelled")]
    Cancelled,
    #[error("file operation failed")]
    Failed,
}
