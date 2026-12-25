use crate::backlog::Backlog;
use crate::clipboard::Clipboards;
use crate::reader::SessionInput;
use crate::{
    ClientCaps, FileRequest, Handshake, InstructionReader, ProtocolPlugin, SessionError,
    SessionLinks, LAG_GIVE_UP, SYNC_INFLIGHT_LIMIT,
};
use base64::Engine;
use bytes::Bytes;
use guac_display::{Display, FlushItem};
use guac_protocol::{BinaryFrame, Instruction, Status};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Bound on queued outgoing instructions. When full, `SessionTx::send` waits (backpressure).
    pub out_queue: usize,
    /// How long plugins and writers get to stop after cancellation before being aborted.
    pub shutdown_grace: Duration,
    /// Maximum clipboard payload accepted from the client, in bytes.
    pub max_clipboard: usize,
    /// When cancelled (server shutdown) the session ends gracefully with a `disconnect`.
    pub shutdown: Option<CancellationToken>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            out_queue: 1024,
            shutdown_grace: Duration::from_secs(5),
            max_clipboard: 256 * 1024,
            shutdown: None,
        }
    }
}

/// Input from the client, already decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    Mouse {
        x: i32,
        y: i32,
        mask: u32,
    },
    Key {
        keysym: u32,
        pressed: bool,
    },
    Resize {
        width: u32,
        height: u32,
    },
    Clipboard(String),
    /// The client lost part of the picture: mark the whole framebuffer dirty and send it again.
    Refresh,
}

struct SyncState {
    start: Instant,
    ledger: watch::Sender<SyncLedger>,
}

/// Unanswered `sync` timestamps kept per session. Far above any limit passed to
/// [`SessionTx::wait_lag`]; it only bounds memory when a client never answers.
const MAX_PENDING_SYNCS: usize = 64;

/// How often a stall that goes on is logged again.
const STALL_REPEAT: Duration = Duration::from_secs(5 * 60);

/// The client stopped answering `sync`; times are milliseconds since the session started.
struct Stall {
    since: u64,
    logged: u64,
}

/// Which `sync` timestamps were sent and which the client has answered.
///
/// Acknowledgement is cumulative: the client renders frames in order, so an
/// answer to one timestamp also settles every earlier one. An answer that goes
/// missing is therefore made good by the next, instead of counting as lag for
/// the rest of the session.
#[derive(Default)]
struct SyncLedger {
    /// Timestamp of the newest `sync` sent (0: none yet).
    sent: u64,
    /// Newest timestamp the client has answered.
    acked: u64,
    /// Sent and not yet settled, oldest first.
    pending: VecDeque<u64>,
    /// Set from the first lag check that gave up until the client has caught up.
    stall: Option<Stall>,
}

impl SyncLedger {
    /// Whether more syncs are unanswered than the lag valve allows.
    fn behind(&self) -> bool {
        self.blocking(SYNC_INFLIGHT_LIMIT as usize).is_some()
    }

    /// A lag check that started waiting at `since` gave up at `now`. Returns how long the client
    /// has been stalled when that is worth logging: once at the start, then every
    /// [`STALL_REPEAT`].
    fn gave_up(&mut self, since: u64, now: u64) -> Option<Duration> {
        if !self.behind() {
            return None; // answered just as the timer fired
        }
        let repeat = STALL_REPEAT.as_millis() as u64;
        let since = match &mut self.stall {
            Some(stall) if now.saturating_sub(stall.logged) < repeat => return None,
            Some(stall) => {
                stall.logged = now;
                stall.since
            }
            None => {
                self.stall = Some(Stall { since, logged: now });
                since
            }
        };
        Some(Duration::from_millis(now.saturating_sub(since)))
    }

    /// Called after an answer arrived: the length of the stall it ended, if it ended one.
    fn recovered(&mut self, now: u64) -> Option<Duration> {
        if self.behind() {
            return None;
        }
        let stall = self.stall.take()?;
        Some(Duration::from_millis(now.saturating_sub(stall.since)))
    }

    /// Record a `sync` sent at `now` and return the timestamp it must carry.
    fn send(&mut self, now: u64) -> u64 {
        self.sent = now.max(self.sent + 1);
        if self.pending.len() == MAX_PENDING_SYNCS {
            self.pending.pop_front();
        }
        self.pending.push_back(self.sent);
        self.sent
    }

    /// Settle everything up to `timestamp`; returns whether that changed anything.
    /// Repeated answers and timestamps that were never sent are ignored.
    fn ack(&mut self, timestamp: u64) -> bool {
        if timestamp <= self.acked || timestamp > self.sent {
            return false;
        }
        self.acked = timestamp;
        while self.pending.front().is_some_and(|t| *t <= timestamp) {
            self.pending.pop_front();
        }
        true
    }

    /// The timestamp that has to be answered before at most `max` syncs are
    /// outstanding; `None` when that already holds.
    fn blocking(&self, max: usize) -> Option<u64> {
        let excess = self.pending.len().checked_sub(max)?;
        self.pending.get(excess.checked_sub(1)?).copied()
    }
}

/// One unit on the server→client output path. Text instructions keep the
/// existing wire encoding; binary frames are marked on the raw stream by
/// [`guac_protocol::binary`] framing (marker + length + payload) and reach
/// the browser as a single WebSocket binary message via the web bridge.
#[derive(Debug)]
pub enum SessionOut {
    Text(Instruction),
    Binary(BinaryFrame),
}

/// Cloneable handle for sending to the client.
#[derive(Clone)]
pub struct SessionTx {
    out: mpsc::Sender<SessionOut>,
    sync: Arc<SyncState>,
    cancel: CancellationToken,
    caps: Arc<ClientCaps>,
    /// Phase 3 Stage 0c: the daemon→front-end H.264 media channel (one Annex-B
    /// access unit per `Bytes`). `None` when the session has no media path
    /// (standalone guacd over TCP, or a front end that did not negotiate the
    /// `webrtc` capability); plugins gate on [`SessionTx::has_media`].
    media: Option<mpsc::Sender<Bytes>>,
    /// Whether the client's system information panel is open.
    sysinfo: watch::Receiver<bool>,
}

impl SessionTx {
    pub fn caps(&self) -> &ClientCaps {
        &self.caps
    }

    /// Whether this session has an H.264 media channel to send to.
    pub fn has_media(&self) -> bool {
        self.media.is_some()
    }

    /// Deliver one encoded H.264 access unit (Annex-B) over the media channel.
    ///
    /// When the session has no media channel this is a deliberate no-op that
    /// still reports `Ok`: a missing channel is a routing fact (standalone
    /// guacd, or a client that did not negotiate `webrtc`), not a session
    /// error, and plugins are expected to gate on [`SessionTx::has_media`]
    /// before encoding anyway. A real send failure (channel closed because
    /// the front end went away) reports [`SessionError::Closed`] like every
    /// other output path.
    pub async fn send_media(&self, h264: Bytes) -> Result<(), SessionError> {
        match &self.media {
            Some(sender) => sender.send(h264).await.map_err(|_| SessionError::Closed),
            None => Ok(()),
        }
    }

    /// Queue an instruction. Waits while the output queue is full.
    pub async fn send(&self, ins: Instruction) -> Result<(), SessionError> {
        self.out
            .send(SessionOut::Text(ins))
            .await
            .map_err(|_| SessionError::Closed)
    }

    /// Queue an instruction only if there is room right now; `false` when it was dropped.
    pub fn try_send(&self, ins: Instruction) -> bool {
        self.out.try_send(SessionOut::Text(ins)).is_ok()
    }

    /// The client's system information panel switch: `true` while it is open. Only ever
    /// changes for clients that announced [`ClientCaps::sysinfo`]; the channel closes when the
    /// client stops being read.
    pub fn sysinfo_switch(&self) -> watch::Receiver<bool> {
        self.sysinfo.clone()
    }

    /// Queue one binary image frame. Only meaningful once the client
    /// announced the `binary` handshake instruction
    /// ([`ClientCaps::binary_frames`]); the writer frames it for the raw
    /// stream regardless, so an accidental frame to a text client would be
    /// silently dropped by its parser — plugins must gate on the capability.
    pub async fn send_frame(&self, frame: BinaryFrame) -> Result<(), SessionError> {
        self.out
            .send(SessionOut::Binary(frame))
            .await
            .map_err(|_| SessionError::Closed)
    }

    /// Send everything dirty on `display` to the client and clear dirty
    /// state. Clients that announced the binary channel ([`ClientCaps`])
    /// receive raw PNG/JPEG bands as binary frames; every other client gets
    /// the classic `size`/`img`/`blob`/`end` text instructions. Returns
    /// whether anything was emitted.
    ///
    /// Control instructions (`sync`, `size` on resize, safe intra-framebuffer
    /// `copy` moves, …) never take the binary path even for binary clients:
    /// a resize is still one text `size` instruction, a copy is still one
    /// text `copy` instruction, bands are frames.
    pub async fn flush_display(&self, display: &mut Display) -> Result<bool, SessionError> {
        if self.caps.binary_frames {
            let mut sent = false;
            for item in display.flush_binary() {
                match item {
                    FlushItem::Size(w, h) => {
                        self.send(Instruction::new(
                            "size",
                            ["0".to_string(), w.to_string(), h.to_string()],
                        ))
                        .await?;
                        sent = true;
                    }
                    FlushItem::Copy {
                        src_x,
                        src_y,
                        w,
                        h,
                        dst_x,
                        dst_y,
                    } => {
                        // copy srcL srcX srcY srcW srcH mask dstL dstX dstY;
                        // single layer, OVER composite (opaque framebuffer).
                        self.send(Instruction::new(
                            "copy",
                            [
                                "0".to_string(),
                                src_x.to_string(),
                                src_y.to_string(),
                                w.to_string(),
                                h.to_string(),
                                guac_display::COMP_OVER.to_string(),
                                "0".to_string(),
                                dst_x.to_string(),
                                dst_y.to_string(),
                            ],
                        ))
                        .await?;
                        sent = true;
                    }
                    FlushItem::Frame(frame) => {
                        self.send_frame(frame).await?;
                        sent = true;
                    }
                }
            }
            Ok(sent)
        } else {
            let out = display.flush();
            let sent = !out.is_empty();
            for ins in out {
                self.send(ins).await?;
            }
            Ok(sent)
        }
    }

    /// Emit a `sync` frame boundary and remember it for lag accounting.
    ///
    /// Timestamps are strictly increasing and never 0: guacamole.js answers a
    /// `sync` only when its timestamp differs from the previous one (initially
    /// 0), so two syncs within one millisecond (idle heartbeat next to a frame)
    /// would otherwise get a single answer.
    pub async fn sync(&self) -> Result<(), SessionError> {
        let now = self.sync.start.elapsed().as_millis() as u64;
        let mut ts = 0;
        // Only answers wake `wait_lag`; sending is not something to wait for.
        self.sync.ledger.send_if_modified(|ledger| {
            ts = ledger.send(now);
            false
        });
        self.send(Instruction::new("sync", [ts.to_string()])).await
    }

    /// Wait until at most `max_unacked` of the `sync` frames sent so far are still unanswered by
    /// the client. An answer settles its own `sync` and all earlier ones.
    ///
    /// Returns whether the wait was actually needed: `true` when the limit was
    /// already exceeded on entry (the client is falling behind), `false` when
    /// the condition held immediately. [`FramePacer`][crate::FramePacer] uses
    /// this as its congestion signal.
    pub async fn wait_lag(&self, max_unacked: u64) -> Result<bool, SessionError> {
        let max = usize::try_from(max_unacked).unwrap_or(usize::MAX);
        let Some(target) = self.sync.ledger.borrow().blocking(max) else {
            return Ok(false);
        };
        let mut rx = self.sync.ledger.subscribe();
        tokio::select! {
            r = rx.wait_for(|ledger| ledger.acked >= target) => match r {
                Ok(_) => Ok(true),
                Err(_) => Err(SessionError::Closed),
            },
            _ = self.cancel.cancelled() => Err(SessionError::Closed),
        }
    }

    /// A lag check that started at `since` gave up without an answer.
    pub(crate) fn note_lag_give_up(&self, since: Instant) {
        let since = since.duration_since(self.sync.start).as_millis() as u64;
        let now = self.sync.start.elapsed().as_millis() as u64;
        let mut stalled = None;
        self.sync.ledger.send_if_modified(|ledger| {
            stalled = ledger.gave_up(since, now);
            false
        });
        if let Some(total) = stalled {
            let total = Duration::from_secs(total.as_secs().max(LAG_GIVE_UP.as_secs()));
            tracing::warn!("client did not acknowledge frames for {total:?}; continuing");
        }
    }

    pub async fn cancelled(&self) {
        self.cancel.cancelled().await
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// What a plugin receives: a send handle plus the stream of client input.
pub struct SessionCtx {
    pub tx: SessionTx,
    pub events: mpsc::Receiver<InputEvent>,
    files: Option<mpsc::Receiver<FileRequest>>,
}

impl SessionCtx {
    /// The front end's file requests. `None` when the session has no file channel (TCP
    /// daemon, or a plugin whose [`ProtocolPlugin::handles_files`] is `false`) and on every
    /// call after the first. See [`FileRequest`] for the channel semantics.
    pub fn take_files(&mut self) -> Option<mpsc::Receiver<FileRequest>> {
        self.files.take()
    }
}

/// Hand the front end's requests to the plugin through a channel the session controls: the
/// front end's channel closes as soon as the session is cancelled or the plugin drops its
/// receiver, even if the plugin moved that receiver into a task that is still running.
async fn forward_files(
    mut from: mpsc::Receiver<FileRequest>,
    to: mpsc::Sender<FileRequest>,
    cancel: CancellationToken,
) {
    loop {
        // Reserve room first so that waiting requests stay in the front end's bounded queue.
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            permit = to.reserve() => match permit {
                Ok(permit) => permit,
                Err(_) => return,
            },
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            _ = to.closed() => return,
            request = from.recv() => match request {
                Some(request) => permit.send(request),
                None => return,
            },
        }
    }
}

fn ack(stream: &str, status: Status) -> Instruction {
    Instruction::new(
        "ack",
        [
            stream.to_string(),
            "OK".to_string(),
            status.code().to_string(),
        ],
    )
}

async fn read_loop<R: AsyncRead + Unpin>(
    mut reader: InstructionReader<R>,
    events: mpsc::Sender<InputEvent>,
    out: mpsc::Sender<SessionOut>,
    sync: Arc<SyncState>,
    max_clipboard: usize,
    sysinfo: Option<watch::Sender<bool>>,
) -> Result<(), SessionError> {
    let mut clipboards = Clipboards::new(max_clipboard);
    let b64 = base64::engine::general_purpose::STANDARD;
    // Events the plugin has not taken yet. When it is not receiving, keep reading so that `sync`
    // and `disconnect` still get through; a full backlog stops the reading again.
    let mut held = Backlog::new(max_clipboard);
    loop {
        let deadline = clipboards.deadline();
        // `InstructionReader::read` is cancel-safe, so losing this `select!` drops no input: its
        // only await is `AsyncReadExt::read`, which has read nothing if cancelled, and the bytes
        // it returned earlier are already kept in the reader's parser and queue.
        let read = async {
            match deadline {
                Some(deadline) => tokio::time::timeout_at(deadline, reader.read())
                    .await
                    .map_err(|_| {
                        SessionError::plugin(Status::ClientTimeout, "Clipboard stream expired.")
                    })?,
                None => reader.read().await,
            }
        };
        let next = tokio::select! {
            biased;
            permit = events.reserve(), if !held.is_empty() => {
                match permit {
                    Ok(permit) => {
                        if let Some(event) = held.pop() {
                            permit.send(event);
                        }
                    }
                    // Plugin no longer listens to events; keep draining input for sync/disconnect.
                    Err(_) => held.clear(),
                }
                continue;
            }
            next = read, if held.has_room() => next?,
        };
        let Some(input) = next else {
            return Ok(());
        };
        let ins = match input {
            SessionInput::Instruction(ins) => ins,
            // The client→server direction has no binary frames (clipboard
            // stays base64 text); a frame here is a protocol curiosity, not
            // an error worth tearing the session down over.
            SessionInput::Binary(frame) => {
                tracing::debug!(stream = frame.stream, "ignoring binary frame from client");
                continue;
            }
        };
        let int = |i: usize| ins.args.get(i).and_then(|s| s.parse::<i64>().ok());
        let ev = match ins.opcode.as_str() {
            "disconnect" => return Ok(()),
            "sync" => {
                if let Some(timestamp) = int(0).and_then(|t| u64::try_from(t).ok()) {
                    let now = sync.start.elapsed().as_millis() as u64;
                    let mut recovered = None;
                    sync.ledger.send_if_modified(|ledger| {
                        let answered = ledger.ack(timestamp);
                        if answered {
                            recovered = ledger.recovered(now);
                        }
                        answered
                    });
                    if let Some(total) = recovered {
                        tracing::info!(
                            "client acknowledges frames again after a {}s stall",
                            total.as_secs()
                        );
                    }
                }
                None
            }
            "mouse" => match (int(0), int(1), int(2)) {
                (Some(x), Some(y), Some(m)) => Some(InputEvent::Mouse {
                    x: x as i32,
                    y: y as i32,
                    mask: m as u32,
                }),
                _ => None, // malformed: ignored, not fatal
            },
            "key" => match (int(0), int(1)) {
                (Some(k), Some(p)) if k >= 0 => Some(InputEvent::Key {
                    keysym: k as u32,
                    pressed: p != 0,
                }),
                _ => None,
            },
            "size" => match (int(0), int(1)) {
                (Some(w), Some(h)) if w > 0 && h > 0 => Some(InputEvent::Resize {
                    width: w as u32,
                    height: h as u32,
                }),
                _ => None,
            },
            "clipboard" => {
                if let Some(id) = ins.args.first() {
                    clipboards.open(id, ins.args.get(1).map(String::as_str))?;
                    let _ = out.send(SessionOut::Text(ack(id, Status::Success))).await;
                }
                None
            }
            "blob" => {
                if let (Some(id), Some(data)) = (ins.args.first(), ins.args.get(1)) {
                    let bytes = b64.decode(data).map_err(|_| {
                        SessionError::plugin(Status::ClientBadRequest, "Invalid clipboard base64.")
                    })?;
                    clipboards.append(id, &bytes)?;
                    let _ = out.send(SessionOut::Text(ack(id, Status::Success))).await;
                }
                None
            }
            "end" => match ins.args.first() {
                Some(id) => {
                    let text = clipboards.finish(id)?;
                    let _ = out.send(SessionOut::Text(ack(id, Status::Success))).await;
                    Some(InputEvent::Clipboard(text))
                }
                None => None,
            },
            "refresh" => Some(InputEvent::Refresh),
            "nop" | "ack" => None,
            "sysinfo" if sysinfo.is_some() => {
                let open = match ins.args.first().map(String::as_str) {
                    Some("1") => Some(true),
                    Some("0") => Some(false),
                    _ => None,
                };
                if let (Some(open), Some(switch)) = (open, &sysinfo) {
                    switch.send_if_modified(|v| std::mem::replace(v, open) != open);
                }
                None
            }
            other => {
                tracing::debug!(opcode = other, "ignoring unsupported input instruction");
                None
            }
        };
        if let Some(ev) = ev {
            held.push(ev);
        }
    }
}

fn client_message(e: &SessionError) -> String {
    match e {
        // C `guac_client_abort` tells the client only "Aborted. See logs."; details stay in the server log.
        SessionError::Plugin { .. } => "Aborted. See logs.".into(),
        SessionError::Timeout => "User is not responding.".into(),
        SessionError::Protocol(_) | SessionError::Handshake(_) => "Protocol violation.".into(),
        SessionError::Io(_) | SessionError::Closed => "Internal error.".into(),
    }
}

/// Drive one connection after a successful handshake until either side ends it.
///
/// `links` carries the optional in-process channels ([`SessionLinks`]); a bare
/// `Option<mpsc::Sender<Bytes>>` is accepted as "media only". The H.264 media
/// sender (Phase 3 Stage 0c) is stored on [`SessionTx`] for plugins to deliver
/// encoded access units via [`SessionTx::send_media`]; `None` keeps the classic
/// display-only path. File requests reach plugins through
/// [`SessionCtx::take_files`].
///
/// Guarantees:
/// * a plugin panic is contained and reported as an `error` to this client only;
/// * client disconnect cancels the plugin, which is aborted after `shutdown_grace`;
/// * the file request channel is closed by the time this returns;
/// * clean end sends `disconnect`; failure sends `error` then `disconnect`.
pub async fn run_session<R, W>(
    reader: InstructionReader<R>,
    mut writer: W,
    hs: Handshake,
    plugin: Arc<dyn ProtocolPlugin>,
    cfg: SessionConfig,
    links: impl Into<SessionLinks>,
) -> Result<(), SessionError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let SessionLinks { media, files, .. } = links.into();
    let cancel = CancellationToken::new();
    // Also cancel when this future is dropped, so nothing keeps serving a vanished session.
    let _cancel_on_drop = cancel.clone().drop_guard();
    // A receiver the plugin will not serve is dropped here, closing the channel.
    let (files, forwarder) = match files.filter(|_| plugin.handles_files()) {
        Some(from) => {
            let (to, plugin_rx) = mpsc::channel(1);
            let task = tokio::spawn(forward_files(from, to, cancel.clone()).in_current_span());
            (Some(plugin_rx), Some(task))
        }
        None => (None, None),
    };
    let (out_tx, mut out_rx) = mpsc::channel::<SessionOut>(cfg.out_queue.max(1));
    let (ev_tx, ev_rx) = mpsc::channel::<InputEvent>(256);
    let sync = Arc::new(SyncState {
        start: Instant::now(),
        ledger: watch::Sender::new(SyncLedger::default()),
    });

    let (sysinfo_tx, sysinfo_rx) = watch::channel(false);
    let sysinfo_tx = hs.caps.sysinfo.then_some(sysinfo_tx);
    let tx = SessionTx {
        out: out_tx.clone(),
        sync: sync.clone(),
        cancel: cancel.clone(),
        caps: Arc::new(hs.caps),
        media,
        sysinfo: sysinfo_rx,
    };
    let ctx = SessionCtx {
        tx,
        events: ev_rx,
        files,
    };

    // Spawned tasks do not inherit the session's span, which names it in the log.
    let mut writer_h = tokio::spawn(
        async move {
            let mut buf = Vec::new();
            'outer: while let Some(out) = out_rx.recv().await {
                match out {
                    SessionOut::Text(ins) => {
                        buf.clear();
                        ins.encode_into(&mut buf);
                        while buf.len() < 64 * 1024 {
                            match out_rx.try_recv() {
                                Ok(SessionOut::Text(more)) => more.encode_into(&mut buf),
                                Ok(SessionOut::Binary(frame)) => {
                                    // Flush the pending text first, then the
                                    // frame: the frame carries its own wire
                                    // framing (marker + length), so the receiver
                                    // can never confuse the two.
                                    writer.write_all(&buf).await?;
                                    writer.flush().await?;
                                    buf.clear();
                                    frame.encode_wire_into(&mut buf);
                                    writer.write_all(&buf).await?;
                                    writer.flush().await?;
                                    buf.clear();
                                    continue 'outer;
                                }
                                Err(_) => break,
                            }
                        }
                        writer.write_all(&buf).await?;
                        writer.flush().await?;
                    }
                    SessionOut::Binary(frame) => {
                        buf.clear();
                        frame.encode_wire_into(&mut buf);
                        writer.write_all(&buf).await?;
                        writer.flush().await?;
                    }
                }
            }
            Ok::<(), std::io::Error>(())
        }
        .in_current_span(),
    );

    let mut reader_h = tokio::spawn(
        read_loop(
            reader,
            ev_tx,
            out_tx.clone(),
            sync,
            cfg.max_clipboard,
            sysinfo_tx,
        )
        .in_current_span(),
    );
    let mut plugin_h = tokio::spawn(plugin.run(ctx, hs.params).in_current_span());

    let report = |e: &SessionError| {
        tracing::warn!(status = e.status().code(), "session aborted: {e}");
        SessionOut::Text(Instruction::new(
            "error",
            [client_message(e), e.status().code().to_string()],
        ))
    };
    let disconnect = || SessionOut::Text(Instruction::new("disconnect", Vec::<String>::new()));

    let result: Result<(), SessionError>;
    tokio::select! {
        r = &mut plugin_h => {
            let first = match r {
                Ok(r) => r,
                Err(j) if j.is_panic() => {
                    tracing::error!("protocol plugin panicked");
                    Err(SessionError::plugin(Status::ServerError, "Internal error."))
                }
                Err(_) => Err(SessionError::Closed),
            };
            // The plugin may only have ended because the reader failed first (its event
            // channel closed); in that case the reader's error is the real cause.
            result = if first.is_ok() && reader_h.is_finished() {
                match (&mut reader_h).await {
                    Ok(Err(e)) => Err(e),
                    _ => first,
                }
            } else {
                first
            };
            if let Err(e) = &result {
                let _ = out_tx.send(report(e)).await;
            }
            let _ = out_tx.send(disconnect()).await;
        }
        _ = async {
            match &cfg.shutdown {
                Some(t) => t.cancelled().await,
                None => std::future::pending().await,
            }
        } => {
            cancel.cancel();
            if tokio::time::timeout(cfg.shutdown_grace, &mut plugin_h).await.is_err() {
                plugin_h.abort();
            }
            let _ = out_tx.send(disconnect()).await;
            result = Ok(());
        }
        r = &mut reader_h => {
            result = match r {
                Ok(r) => r,
                Err(_) => Err(SessionError::Closed),
            };
            cancel.cancel();
            if tokio::time::timeout(cfg.shutdown_grace, &mut plugin_h).await.is_err() {
                plugin_h.abort();
            }
            if let Err(e) = &result {
                if matches!(e, SessionError::Protocol(_) | SessionError::Timeout | SessionError::Plugin { .. }) {
                    let _ = out_tx.send(report(e)).await;
                }
            }
            let _ = out_tx.send(disconnect()).await;
        }
    }

    cancel.cancel();
    if let Some(forwarder) = forwarder {
        let _ = forwarder.await;
    }
    reader_h.abort();
    drop(out_tx);
    if tokio::time::timeout(cfg.shutdown_grace, &mut writer_h)
        .await
        .is_err()
    {
        writer_h.abort();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_timestamps_are_distinct_and_never_zero() {
        let mut ledger = SyncLedger::default();
        assert_eq!([ledger.send(0), ledger.send(0), ledger.send(1)], [1, 2, 3]);
        assert_eq!(ledger.send(50), 50);
        assert_eq!(ledger.send(49), 51, "a clock step back must not repeat");
    }

    #[test]
    fn an_answer_settles_all_earlier_syncs() {
        let mut ledger = SyncLedger::default();
        for now in [10, 20, 30, 40, 50] {
            ledger.send(now);
        }
        assert_eq!(ledger.blocking(5), None);
        assert_eq!(ledger.blocking(3), Some(20));
        assert_eq!(ledger.blocking(0), Some(50));
        assert!(ledger.ack(40), "10, 20 and 30 were never answered");
        assert_eq!(ledger.blocking(1), None);
        assert_eq!(ledger.blocking(0), Some(50));
    }

    #[test]
    fn repeated_stale_and_unsent_answers_are_ignored() {
        let mut ledger = SyncLedger::default();
        ledger.send(10);
        ledger.send(20);
        assert!(!ledger.ack(21), "never sent");
        assert!(!ledger.ack(0));
        assert!(ledger.ack(20));
        assert!(!ledger.ack(20), "repeated");
        assert!(!ledger.ack(10), "out of order");
        assert_eq!(ledger.blocking(0), None);
    }

    #[test]
    fn a_stall_is_reported_at_its_start_then_every_five_minutes_until_answered() {
        let mut ledger = SyncLedger::default();
        for now in [1, 2, 3, 4] {
            ledger.send(now);
        }
        let secs = |d: Option<Duration>| d.map(|d| d.as_secs());
        assert_eq!(secs(ledger.gave_up(0, 10_000)), Some(10));
        // Further lag checks give up every ten seconds; they stay quiet.
        for now in (20_000..310_000).step_by(10_000) {
            ledger.send(now);
            assert_eq!(ledger.gave_up(now - 10_000, now), None, "at {now}");
        }
        assert_eq!(secs(ledger.gave_up(300_000, 310_000)), Some(310));
        assert_eq!(ledger.gave_up(310_000, 320_000), None);
        assert_eq!(secs(ledger.gave_up(600_000, 610_000)), Some(610));

        // An answer that leaves the client too far behind is not a recovery.
        assert!(ledger.ack(1));
        assert_eq!(ledger.recovered(620_000), None);
        let newest = ledger.sent;
        assert!(ledger.ack(newest));
        assert_eq!(secs(ledger.recovered(700_000)), Some(700));
        assert_eq!(ledger.recovered(700_001), None, "reported once");

        // The next stall starts over.
        for now in [800_000, 800_001, 800_002, 800_003] {
            ledger.send(now);
        }
        assert_eq!(secs(ledger.gave_up(801_000, 811_000)), Some(10));
    }

    #[test]
    fn no_stall_without_unanswered_syncs() {
        let mut ledger = SyncLedger::default();
        ledger.send(1);
        assert_eq!(ledger.gave_up(0, 10_000), None);
        assert_eq!(ledger.recovered(10_000), None);
    }

    #[test]
    fn a_client_that_never_answers_cannot_grow_the_ledger() {
        let mut ledger = SyncLedger::default();
        for now in 0..10_000 {
            ledger.send(now);
        }
        assert_eq!(ledger.pending.len(), MAX_PENDING_SYNCS);
        assert!(ledger.blocking(3).is_some());
        let newest = ledger.sent;
        assert!(ledger.ack(newest));
        assert_eq!(ledger.blocking(0), None);
    }
}
