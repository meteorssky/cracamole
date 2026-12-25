//! A session with a file channel against the in-process server.
#![allow(dead_code)]

use crate::common::sftp::{Fs, Subsystem};
use crate::common::{start_server, Behaviour, TestServer};
use bytes::Bytes;
use guac_protocol::Instruction;
use guac_session::*;
use guac_testkit::SimClient;
use proto_ssh::SshPlugin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::duplex;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub const SOON: Duration = Duration::from_secs(20);

pub struct Rig {
    pub srv: TestServer,
    pub client: SimClient,
    pub files: mpsc::Sender<FileRequest>,
    pub shutdown: CancellationToken,
    pub server: tokio::task::JoinHandle<Result<(), SessionError>>,
}

pub fn fake(fs: &Fs) -> Behaviour {
    Behaviour {
        sftp: Subsystem::Fake(fs.clone()),
        ..Default::default()
    }
}

/// A connected session with `enable-sftp`, plus any further parameters.
pub async fn connect(beh: Behaviour, extra: &[(&str, &str)]) -> Rig {
    let srv = start_server(beh).await;
    let port = srv.addr.port().to_string();
    let key = srv.host_key.public_key().to_openssh().unwrap();
    let mut values = vec![
        ("hostname", "127.0.0.1"),
        ("port", port.as_str()),
        ("host-key", key.as_str()),
        ("username", "alice"),
        ("password", "secret"),
    ];
    if !extra.iter().any(|(k, _)| *k == "enable-sftp") {
        values.push(("enable-sftp", "true"));
    }
    values.extend_from_slice(extra);
    let plugin: Arc<dyn ProtocolPlugin> = Arc::new(SshPlugin);
    let (c, s) = duplex(4 << 20);
    let (files, files_rx) = mpsc::channel(4);
    let shutdown = CancellationToken::new();
    let cfg = SessionConfig {
        shutdown: Some(shutdown.clone()),
        ..Default::default()
    };
    let server = tokio::spawn(async move {
        let (r, mut w) = tokio::io::split(s);
        let mut reader = InstructionReader::new(r);
        reader.read().await?;
        let hs = handshake(
            &mut reader,
            &mut w,
            plugin.arg_names(),
            "$files",
            HANDSHAKE_TIMEOUT,
        )
        .await?;
        let links = SessionLinks {
            media: None,
            files: Some(files_rx),
            ..Default::default()
        };
        run_session(reader, w, hs, plugin, cfg, links).await
    });
    let mut client = SimClient::new(c);
    client.handshake("ssh", &values, 800, 480).await;
    Rig {
        srv,
        client,
        files,
        shutdown,
        server,
    }
}

pub async fn answer<T>(reply: oneshot::Receiver<Result<T, FileError>>) -> Result<T, FileError> {
    tokio::time::timeout(SOON, reply)
        .await
        .expect("no reply")
        .expect("request dropped")
}

pub async fn wait_until<F: FnMut() -> bool>(what: &str, mut f: F) {
    for _ in 0..1000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

pub struct Upload {
    pub chunks: mpsc::Sender<WriteChunk>,
    pub reply: oneshot::Receiver<Result<u64, FileError>>,
}

impl Upload {
    pub async fn send(&self, data: &[u8]) -> bool {
        let data = WriteChunk::Data(Bytes::copy_from_slice(data));
        self.chunks.send(data).await.is_ok()
    }

    pub async fn finish(self) -> Result<u64, FileError> {
        let _ = self.chunks.send(WriteChunk::Finish).await;
        answer(self.reply).await
    }
}

impl Rig {
    pub async fn list(&self, path: Option<&str>) -> Result<Listing, FileError> {
        let (reply, rx) = oneshot::channel();
        let path = path.map(str::to_string);
        self.files
            .send(FileRequest::List {
                path,
                reply,
                trace: Default::default(),
            })
            .await
            .unwrap();
        answer(rx).await
    }

    pub async fn stat(&self, path: &str) -> Result<FileEntry, FileError> {
        let (reply, rx) = oneshot::channel();
        let path = path.to_string();
        self.files
            .send(FileRequest::Stat {
                path,
                reply,
                trace: Default::default(),
            })
            .await
            .unwrap();
        answer(rx).await
    }

    pub async fn open(&self, path: &str) -> Result<FileRead, FileError> {
        let (reply, rx) = oneshot::channel();
        let path = path.to_string();
        self.files
            .send(FileRequest::Read {
                path,
                reply,
                trace: Default::default(),
            })
            .await
            .unwrap();
        answer(rx).await
    }

    /// The whole download, or the error that ended it. Checks the announced size.
    pub async fn download(&self, path: &str) -> Result<Vec<u8>, FileError> {
        let mut read = self.open(path).await?;
        let mut data = Vec::new();
        while let Some(chunk) = tokio::time::timeout(SOON, read.chunks.recv())
            .await
            .expect("download stalled")
        {
            data.extend_from_slice(&chunk?);
        }
        assert_eq!(read.size, Some(data.len() as u64), "silently truncated");
        Ok(data)
    }

    pub async fn upload(&self, path: &str, overwrite: bool) -> Upload {
        let (chunks, rx) = mpsc::channel(1);
        let (reply, answer) = oneshot::channel();
        self.files
            .send(FileRequest::Write {
                path: path.to_string(),
                overwrite,
                chunks: rx,
                reply,
                trace: Default::default(),
            })
            .await
            .unwrap();
        Upload {
            chunks,
            reply: answer,
        }
    }

    pub async fn put(&self, path: &str, overwrite: bool, data: &[u8]) -> Result<u64, FileError> {
        let upload = self.upload(path, overwrite).await;
        for chunk in data.chunks(1 << 20) {
            if !upload.send(chunk).await {
                break;
            }
        }
        upload.finish().await
    }

    /// Press `x` and wait until a frame reaches the client: the echo has made the round trip.
    pub async fn echo(&mut self) -> Duration {
        // Let earlier output settle so that it is not taken for the echo.
        self.pump(Duration::from_millis(40)).await;
        let before = self.srv.rec.lock().unwrap().received.len();
        let started = std::time::Instant::now();
        for pressed in ["1", "0"] {
            self.client
                .send(Instruction::new("key", ["120", pressed]))
                .await
                .unwrap();
        }
        loop {
            let i = self.client.recv().await.expect("session ended");
            assert_ne!(i.opcode, "error", "{:?}", i.args);
            if i.opcode == "sync" {
                self.client
                    .send(Instruction::new("sync", [&i.args[0]]))
                    .await
                    .unwrap();
                if self.srv.rec.lock().unwrap().received.len() > before {
                    return started.elapsed();
                }
            }
        }
    }

    pub async fn pump(&mut self, quiet: Duration) {
        while let Some(i) = self.client.recv_within(quiet).await {
            if i.opcode == "sync" {
                self.client
                    .send(Instruction::new("sync", [&i.args[0]]))
                    .await
                    .unwrap();
            }
        }
    }

    pub async fn disconnect(&mut self) {
        self.client
            .send(Instruction::new("disconnect", Vec::<String>::new()))
            .await
            .unwrap();
    }

    /// The session ends cleanly; returns how long that took.
    pub async fn ended(&mut self) -> Duration {
        let started = std::time::Instant::now();
        tokio::time::timeout(SOON, &mut self.server)
            .await
            .expect("session did not end")
            .unwrap()
            .unwrap();
        started.elapsed()
    }
}
