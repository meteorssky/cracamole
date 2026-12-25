//! The in-process file request channel: delivery, closure and abort semantics.

use bytes::Bytes;
use guac_protocol::Instruction;
use guac_session::*;
use guac_testkit::SimClient;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::duplex;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Generous bound on things that must happen "immediately".
const SOON: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Answers requests until the channel closes or the session is cancelled.
    Serve,
    /// Does not handle files (the trait default) but stays connected.
    Unsupported,
    /// Handles files but drops the receiver for this connection.
    Drop,
    /// Takes one request, then panics while holding the receiver.
    Panic,
    /// Moves the receiver somewhere that outlives the session.
    Leak,
}

/// Where `Mode::Leak` parks the receiver.
type Parked = Arc<Mutex<Option<mpsc::Receiver<FileRequest>>>>;

struct FilePlugin {
    mode: Mode,
    parked: Parked,
    /// Reports how each transfer ended, as the plugin saw it.
    events: mpsc::UnboundedSender<String>,
}

fn entry(name: &str) -> FileEntry {
    FileEntry {
        name: name.to_string(),
        kind: FileKind::File,
        size: Some(3),
        modified: None,
        operable: true,
    }
}

async fn serve(request: FileRequest, events: mpsc::UnboundedSender<String>) {
    match request {
        FileRequest::List { path, reply, .. } => {
            let _ = reply.send(Ok(Listing {
                path: path.unwrap_or_else(|| "/home".into()),
                entries: vec![entry("a")],
                truncated: false,
                can_upload: true,
                can_download: true,
            }));
        }
        FileRequest::Stat { path, reply, .. } => {
            let _ = reply.send(if path == "/a" {
                Ok(entry("a"))
            } else {
                Err(FileError::NotFound)
            });
        }
        FileRequest::Read { reply, .. } => {
            let (tx, chunks) = mpsc::channel(1);
            let _ = reply.send(Ok(FileRead {
                name: "a".into(),
                size: None,
                chunks,
            }));
            // Endless until the requester gives up.
            while tx.send(Ok(Bytes::from_static(b"abc"))).await.is_ok() {}
            let _ = events.send("read cancelled".into());
        }
        FileRequest::Write {
            mut chunks, reply, ..
        } => {
            let mut written = 0;
            while let Some(chunk) = chunks.recv().await {
                match chunk {
                    WriteChunk::Data(data) => written += data.len() as u64,
                    WriteChunk::Finish => {
                        let _ = events.send(format!("write committed {written}"));
                        let _ = reply.send(Ok(written));
                        return;
                    }
                }
            }
            let _ = events.send("write aborted".into());
        }
    }
}

impl ProtocolPlugin for FilePlugin {
    fn name(&self) -> &'static str {
        "files-test"
    }
    fn arg_names(&self) -> &'static [&'static str] {
        &[]
    }
    fn handles_files(&self) -> bool {
        self.mode != Mode::Unsupported
    }
    fn run(&self, mut ctx: SessionCtx, _params: Params) -> BoxFuture<Result<(), SessionError>> {
        let (mode, parked, events) = (self.mode, self.parked.clone(), self.events.clone());
        Box::pin(async move {
            let files = ctx.take_files();
            assert!(ctx.take_files().is_none(), "the receiver is taken once");
            ctx.tx
                .send(Instruction::new(
                    "files",
                    [files.is_some().to_string(), ctx.tx.has_media().to_string()],
                ))
                .await?;
            match (mode, files) {
                (Mode::Serve, Some(mut files)) => loop {
                    tokio::select! {
                        _ = ctx.tx.cancelled() => return Ok(()),
                        request = files.recv() => match request {
                            Some(request) => {
                                tokio::spawn(serve(request, events.clone()));
                            }
                            None => break,
                        },
                    }
                },
                (Mode::Panic, Some(mut files)) => {
                    let _request = files.recv().await;
                    panic!("plugin failure");
                }
                (Mode::Leak, files) => *parked.lock().unwrap() = files,
                (_, files) => drop(files),
            }
            while ctx.events.recv().await.is_some() {}
            Ok(())
        })
    }
}

struct Harness {
    client: SimClient,
    files: mpsc::Sender<FileRequest>,
    shutdown: CancellationToken,
    events: mpsc::UnboundedReceiver<String>,
    parked: Parked,
    server: tokio::task::JoinHandle<Result<(), SessionError>>,
}

/// Start a session and wait until the plugin runs; returns what it reported about its channels.
async fn start(mode: Mode, media: Option<mpsc::Sender<Bytes>>) -> (Harness, Vec<String>) {
    let (client_side, server_side) = duplex(64 * 1024);
    let (files, files_rx) = mpsc::channel(4);
    let (events_tx, events) = mpsc::unbounded_channel();
    let parked = Parked::default();
    let plugin: Arc<dyn ProtocolPlugin> = Arc::new(FilePlugin {
        mode,
        parked: parked.clone(),
        events: events_tx,
    });
    let shutdown = CancellationToken::new();
    let cfg = SessionConfig {
        shutdown_grace: Duration::from_millis(200),
        shutdown: Some(shutdown.clone()),
        ..Default::default()
    };
    let server = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(server_side);
        let mut reader = InstructionReader::new(r);
        reader.read().await?.ok_or(SessionError::Closed)?; // select
        let hs = handshake(
            &mut reader,
            &mut w,
            plugin.arg_names(),
            "$files",
            HANDSHAKE_TIMEOUT,
        )
        .await?;
        let links = SessionLinks {
            media,
            files: Some(files_rx),
            ..Default::default()
        };
        run_session(reader, w, hs, plugin, cfg, links).await
    });
    let mut client = SimClient::new(client_side);
    client.handshake("files-test", &[], 800, 600).await;
    let ready = client.expect("files").await.args;
    let harness = Harness {
        client,
        files,
        shutdown,
        events,
        parked,
        server,
    };
    (harness, ready)
}

fn stat(path: &str) -> (FileRequest, oneshot::Receiver<Result<FileEntry, FileError>>) {
    let (reply, answer) = oneshot::channel();
    let path = path.to_string();
    (
        FileRequest::Stat {
            path,
            reply,
            trace: Default::default(),
        },
        answer,
    )
}

/// The channel is closed for good: waiting sees it and sending fails.
async fn assert_closed(files: &mpsc::Sender<FileRequest>) {
    tokio::time::timeout(SOON, files.closed())
        .await
        .expect("file channel still open");
    assert!(files.send(stat("/a").0).await.is_err());
}

async fn event(h: &mut Harness) -> String {
    tokio::time::timeout(SOON, h.events.recv())
        .await
        .expect("no plugin event")
        .expect("plugin events closed")
}

#[tokio::test]
async fn requests_reach_the_plugin_and_are_answered() {
    let (media_tx, _media_rx) = mpsc::channel(1);
    let (mut h, ready) = start(Mode::Serve, Some(media_tx)).await;
    assert_eq!(ready, ["true", "true"], "media and files side by side");

    let (reply, answer) = oneshot::channel();
    h.files
        .send(FileRequest::List {
            path: None,
            reply,
            trace: Default::default(),
        })
        .await
        .unwrap();
    let listing = answer.await.unwrap().unwrap();
    assert_eq!(listing.path, "/home");
    assert_eq!(listing.entries, [entry("a")]);

    let (request, answer) = stat("/missing");
    h.files.send(request).await.unwrap();
    assert_eq!(answer.await.unwrap(), Err(FileError::NotFound));

    let (chunks_tx, chunks) = mpsc::channel(1);
    let (reply, answer) = oneshot::channel();
    h.files
        .send(FileRequest::Write {
            path: "/a".into(),
            overwrite: false,
            chunks,
            reply,
            trace: Default::default(),
        })
        .await
        .unwrap();
    for chunk in [
        WriteChunk::Data(Bytes::from_static(b"hello")),
        WriteChunk::Data(Bytes::from_static(b" you")),
        WriteChunk::Finish,
    ] {
        chunks_tx.send(chunk).await.unwrap();
    }
    assert_eq!(answer.await.unwrap(), Ok(9));
    assert_eq!(event(&mut h).await, "write committed 9");
}

#[tokio::test]
async fn either_side_notices_a_dropped_transfer_end() {
    let (mut h, _) = start(Mode::Serve, None).await;

    let (reply, answer) = oneshot::channel();
    h.files
        .send(FileRequest::Read {
            path: "/a".into(),
            reply,
            trace: Default::default(),
        })
        .await
        .unwrap();
    let mut read = answer.await.unwrap().unwrap();
    assert_eq!(read.chunks.recv().await.unwrap().unwrap(), "abc");
    drop(read);
    assert_eq!(event(&mut h).await, "read cancelled");

    // The requester going away without `Finish` aborts the upload.
    let (chunks_tx, chunks) = mpsc::channel(1);
    let (reply, _answer) = oneshot::channel();
    h.files
        .send(FileRequest::Write {
            path: "/a".into(),
            overwrite: true,
            chunks,
            reply,
            trace: Default::default(),
        })
        .await
        .unwrap();
    chunks_tx
        .send(WriteChunk::Data(Bytes::from_static(b"part")))
        .await
        .unwrap();
    drop(chunks_tx);
    assert_eq!(event(&mut h).await, "write aborted");
}

#[tokio::test]
async fn a_plugin_without_file_support_closes_the_channel_at_once() {
    let (h, ready) = start(Mode::Unsupported, None).await;
    assert_eq!(ready, ["false", "false"]);
    assert_closed(&h.files).await;
    assert!(!h.server.is_finished(), "the session itself keeps running");
}

#[tokio::test]
async fn a_plugin_dropping_the_receiver_closes_the_channel() {
    let (h, ready) = start(Mode::Drop, None).await;
    assert_eq!(ready, ["true", "false"]);
    assert_closed(&h.files).await;
    assert!(!h.server.is_finished());
}

#[tokio::test]
async fn a_server_shutdown_closes_the_channel() {
    let (h, _) = start(Mode::Serve, None).await;
    h.shutdown.cancel();
    assert_closed(&h.files).await;
    h.server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_client_disconnect_closes_the_channel() {
    let (mut h, _) = start(Mode::Serve, None).await;
    h.client
        .send(Instruction::new("disconnect", Vec::<String>::new()))
        .await
        .unwrap();
    h.server.await.unwrap().unwrap();
    assert!(
        h.files.is_closed(),
        "closed by the time the session returns"
    );
}

#[tokio::test]
async fn a_plugin_panic_closes_the_channel_and_fails_the_pending_request() {
    let (h, _) = start(Mode::Panic, None).await;
    let (request, answer) = stat("/a");
    h.files.send(request).await.unwrap();
    let answer = tokio::time::timeout(SOON, answer).await.unwrap();
    assert!(answer.is_err(), "the reply is dropped, not left pending");
    assert!(h.server.await.unwrap().is_err());
    assert!(h.files.is_closed());
}

#[tokio::test]
async fn a_leaked_receiver_cannot_keep_the_channel_open() {
    let (mut h, _) = start(Mode::Leak, None).await;
    // Nobody reads the leaked receiver: one request is handed over, one waits.
    let (first, _first_answer) = stat("/a");
    let (second, second_answer) = stat("/a");
    h.files.send(first).await.unwrap();
    h.files.send(second).await.unwrap();
    h.client
        .send(Instruction::new("disconnect", Vec::<String>::new()))
        .await
        .unwrap();
    h.server.await.unwrap().unwrap();
    assert!(h.files.is_closed());
    let second = tokio::time::timeout(SOON, second_answer).await.unwrap();
    assert!(second.is_err(), "queued requests are dropped");
    assert!(h.parked.lock().unwrap().is_some());
}

#[test]
fn debug_output_of_a_request_has_no_path() {
    let (request, _answer) = stat("/home/secret");
    assert_eq!(format!("{request:?}"), "FileRequest::Stat");
}
