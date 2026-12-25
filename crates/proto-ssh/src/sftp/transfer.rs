//! Downloads and uploads.

use super::link::{Conn, POSIX_RENAME};
use super::{path, Service, CHUNK, DOWNLOAD_QUEUE, IN_FLIGHT};
use bytes::Bytes;
use guac_session::{FileError, FileRead, FileReply, FileTrace, WriteChunk};
use russh::client;
use russh_sftp::client::error::Error;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, Packet, StatusCode};
use std::collections::VecDeque;
use std::sync::Arc;
use tokio::sync::{mpsc, OwnedSemaphorePermit};
use tokio::task::JoinHandle;
use tracing::Instrument;

type Chunks = mpsc::Sender<Result<Bytes, FileError>>;

// ---- download ----

struct Download {
    conn: Arc<Conn>,
    handle: String,
    name: String,
    size: u64,
}

async fn open_download<H: client::Handler + 'static>(
    service: &Service<H>,
    path: &str,
    trace: &FileTrace,
) -> Result<Download, FileError> {
    if !service.options.can_download {
        trace.fail("policy", None);
        return Err(FileError::Forbidden);
    }
    let path = path::validate(path).inspect_err(|_| trace.fail("path", None))?;
    let conn = service.conn(trace).await?;
    // Checked before opening: opening a FIFO can hang the whole SFTP server.
    let attrs = conn.check(
        trace,
        "stat",
        service
            .or_stop(async { Ok(conn.raw.stat(path).await) })
            .await?,
    )?;
    if attrs.attrs.file_type() != FileType::File {
        trace.fail("stat", None);
        return Err(FileError::Invalid);
    }
    let handle = conn.check(
        trace,
        "open",
        conn.raw
            .open(path, OpenFlags::READ, FileAttributes::empty())
            .await,
    )?;
    let handle = handle.handle;
    let attrs = conn.check(trace, "fstat", conn.raw.fstat(handle.as_str()).await);
    let size = attrs.and_then(|a| match (a.attrs.file_type(), a.attrs.size) {
        // Some servers omit the type here; `stat` already established it.
        (FileType::File, Some(size)) => Ok(size),
        (_, Some(size)) if a.attrs.permissions.is_none() => Ok(size),
        _ => Err(FileError::Failed),
    });
    match size {
        Ok(size) => Ok(Download {
            name: path::name(path).to_string(),
            conn,
            handle,
            size,
        }),
        Err(e) => {
            trace.fail("fstat", None);
            let _ = conn.check(trace, "close", conn.raw.close(handle).await);
            Err(e)
        }
    }
}

/// Exactly `len` bytes at `offset`; the file ending earlier is a failure.
async fn read_exact(
    conn: Arc<Conn>,
    handle: String,
    offset: u64,
    len: usize,
    trace: FileTrace,
) -> Result<Bytes, FileError> {
    let mut buf = Vec::new();
    while buf.len() < len {
        let want = len - buf.len();
        let data = conn.check(
            &trace,
            "read",
            conn.raw
                .read(handle.as_str(), offset + buf.len() as u64, want as u32)
                .await,
        );
        let data = data.map_err(|_| FileError::Failed)?.data;
        if data.is_empty() || data.len() > want {
            trace.fail("read", Some("Short"));
            return Err(FileError::Failed);
        }
        if buf.is_empty() && data.len() == len {
            return Ok(data.into());
        }
        buf.extend_from_slice(&data);
    }
    Ok(buf.into())
}

/// Send the file up to its size at open time. `Ok` also covers a requester that gave up.
async fn pump(
    stop: &tokio_util::sync::CancellationToken,
    file: &Download,
    out: &Chunks,
    trace: &FileTrace,
) -> Result<(), FileError> {
    let mut next = 0;
    let mut flight: VecDeque<JoinHandle<Result<Bytes, FileError>>> = VecDeque::new();
    loop {
        while next < file.size && flight.len() < IN_FLIGHT {
            let len = (file.size - next).min(CHUNK as u64) as usize;
            let read = read_exact(
                file.conn.clone(),
                file.handle.clone(),
                next,
                len,
                trace.clone(),
            );
            flight.push_back(tokio::spawn(read.in_current_span()));
            next += len as u64;
        }
        let Some(read) = flight.pop_front() else {
            return Ok(());
        };
        let data = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(FileError::Cancelled),
            _ = out.closed() => return Ok(()),
            r = read => r.map_err(|_| FileError::Failed)??,
        };
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(FileError::Cancelled),
            r = out.send(Ok(data)) => {
                if r.is_err() {
                    return Ok(());
                }
            }
        }
    }
}

pub(super) async fn read<H: client::Handler + 'static>(
    service: Arc<Service<H>>,
    path: String,
    reply: FileReply<FileRead>,
    permit: OwnedSemaphorePermit,
    trace: FileTrace,
) {
    let file = match open_download(&service, &path, &trace).await {
        Ok(file) => file,
        Err(e) => {
            drop(permit);
            let _ = reply.send(Err(e));
            return;
        }
    };
    let (out, chunks) = mpsc::channel(DOWNLOAD_QUEUE + 1);
    // A slot kept free for the error, so that reporting it never waits for the requester.
    let spare = out.clone().try_reserve_owned();
    let opened = FileRead {
        name: file.name.clone(),
        size: Some(file.size),
        chunks,
    };
    let result = match &spare {
        Ok(_) if reply.send(Ok(opened)).is_ok() => pump(&service.stop, &file, &out, &trace).await,
        _ => Ok(()),
    };
    if let (Err(e), Ok(spare)) = (result, spare) {
        tracing::debug!("SFTP download ended: {e}");
        spare.send(Err(e));
    }
    if !service.stop.is_cancelled() {
        let closed = file.conn.raw.close(file.handle).await;
        let _ = file.conn.check(&trace, "close", closed);
    }
    // Released before the end of data is visible to the requester.
    drop(permit);
}

// ---- upload ----

/// The attributes of the entry itself, `None` when there is none.
async fn lookup(
    conn: &Conn,
    trace: &FileTrace,
    path: &str,
) -> Result<Option<FileAttributes>, FileError> {
    match conn.raw.lstat(path).await {
        Err(Error::Status(s)) if s.status_code == StatusCode::NoSuchFile => Ok(None),
        r => conn.check(trace, "lstat", r).map(|a| Some(a.attrs)),
    }
}

/// A hidden sibling with an unpredictable name.
fn temporary(dir: &str, suffix: &str) -> String {
    let random = u128::from_ne_bytes(rand::random());
    path::join(dir, &format!(".cracamole-{random:032x}.{suffix}"))
}

struct Upload {
    conn: Arc<Conn>,
    /// The file to create or replace, with symbolic links already followed.
    target: String,
    dir: String,
    part: String,
    handle: String,
    /// Permission bits of the file being replaced.
    mode: Option<u32>,
}

/// Where to write and which permissions to keep.
async fn destination(
    conn: &Conn,
    path: &str,
    overwrite: bool,
    trace: &FileTrace,
) -> Result<(String, Option<u32>), FileError> {
    let Some(mut attrs) = lookup(conn, trace, path).await? else {
        return Ok((path.to_string(), None));
    };
    if !overwrite {
        trace.fail("lstat", None);
        return Err(FileError::Exists);
    }
    let mut target = path.to_string();
    if attrs.file_type() == FileType::Symlink {
        // Replace what the link points to and leave the link alone.
        let real = conn.check(trace, "realpath", conn.raw.realpath(path).await)?;
        let real = real.files.into_iter().next().ok_or(FileError::Failed)?;
        // A lossily decoded path would name something else.
        if real.filename.contains('\u{FFFD}') {
            return Err(FileError::Invalid);
        }
        target = path::validate(&real.filename)?.to_string();
        attrs = lookup(conn, trace, &target)
            .await?
            .ok_or(FileError::NotFound)?;
    }
    if attrs.file_type() != FileType::File {
        trace.fail("lstat", None);
        return Err(FileError::Invalid);
    }
    Ok((target, attrs.permissions.map(|p| p & 0o7777)))
}

async fn open_upload<H: client::Handler + 'static>(
    service: &Service<H>,
    path: &str,
    overwrite: bool,
    trace: &FileTrace,
) -> Result<Upload, FileError> {
    if !service.options.can_upload {
        trace.fail("policy", None);
        return Err(FileError::Forbidden);
    }
    path::split_file(path).inspect_err(|_| trace.fail("path", None))?;
    let conn = service.conn(trace).await?;
    let (target, mode) = service
        .or_stop(destination(&conn, path, overwrite, trace))
        .await?;
    let dir = path::split_file(&target)?.0.to_string();
    let part = temporary(&dir, "part");
    let mut attrs = FileAttributes::empty();
    // Private until the original permissions are restored.
    attrs.permissions = mode.map(|_| 0o600);
    // Not abandoned on cancellation: the file it creates has to be removed.
    let opened = conn
        .raw
        .open(
            part.as_str(),
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            attrs,
        )
        .await;
    // A lost reply may hide a file that was created.
    if matches!(opened, Err(Error::Timeout)) {
        trace.fail("open", Some("Timeout"));
        let _ = conn.check(trace, "remove", conn.raw.remove(part.as_str()).await);
    }
    let handle = conn.check(trace, "open", opened)?.handle;
    Ok(Upload {
        conn,
        target,
        dir,
        part,
        handle,
        mode,
    })
}

async fn settle(flight: &mut VecDeque<JoinHandle<Result<(), FileError>>>) -> Result<(), FileError> {
    match flight.pop_front() {
        Some(write) => write.await.map_err(|_| FileError::Failed)?,
        None => Ok(()),
    }
}

/// Write until `Finish`; anything else is an abort.
async fn receive(
    upload: &Upload,
    chunks: &mut mpsc::Receiver<WriteChunk>,
    trace: &FileTrace,
) -> Result<u64, FileError> {
    let mut offset = 0;
    let mut flight = VecDeque::new();
    loop {
        match chunks.recv().await {
            None => return Err(FileError::Cancelled),
            Some(WriteChunk::Finish) => break,
            Some(WriteChunk::Data(data)) => {
                for piece in data.chunks(CHUNK) {
                    if flight.len() == IN_FLIGHT {
                        settle(&mut flight).await?;
                    }
                    let (conn, handle, piece) =
                        (upload.conn.clone(), upload.handle.clone(), piece.to_vec());
                    let at = offset;
                    offset += piece.len() as u64;
                    let trace = trace.clone();
                    let write = async move {
                        let written = conn.raw.write(handle, at, piece).await;
                        conn.check(&trace, "write", written).map(drop)
                    };
                    flight.push_back(tokio::spawn(write.in_current_span()));
                }
            }
        }
    }
    while !flight.is_empty() {
        settle(&mut flight).await?;
    }
    Ok(offset)
}

async fn rename(conn: &Conn, trace: &FileTrace, from: &str, to: &str) -> Result<(), FileError> {
    conn.check(trace, "rename", conn.raw.rename(from, to).await)
        .map(drop)
}

/// Atomic replacement, an OpenSSH extension.
async fn posix_rename(
    conn: &Conn,
    trace: &FileTrace,
    from: &str,
    to: &str,
) -> Result<(), FileError> {
    let mut data = Vec::new();
    for s in [from, to] {
        data.extend_from_slice(&(s.len() as u32).to_be_bytes());
        data.extend_from_slice(s.as_bytes());
    }
    let reply = conn
        .raw
        .extended(POSIX_RENAME, data)
        .await
        .and_then(|packet| match packet {
            Packet::Status(s) if s.status_code == StatusCode::Ok => Ok(()),
            Packet::Status(s) => Err(Error::Status(s)),
            _ => Err(Error::UnexpectedPacket),
        });
    conn.check(trace, "rename", reply)
}

/// Give the finished temporary file its real name.
async fn commit(upload: &Upload, overwrite: bool, trace: &FileTrace) -> Result<(), FileError> {
    let Upload {
        conn,
        target,
        dir,
        part,
        ..
    } = upload;
    let existing = lookup(conn, trace, target).await?;
    if !overwrite {
        if existing.is_some() {
            trace.fail("commit", None);
            return Err(FileError::Exists);
        }
        // SFTP rename refuses an existing destination, closing the gap after the check.
        return match rename(conn, trace, part, target).await {
            Err(_) if matches!(lookup(conn, trace, target).await, Ok(Some(_))) => {
                Err(FileError::Exists)
            }
            r => r,
        };
    }
    match existing {
        None => rename(conn, trace, part, target).await,
        Some(a) if a.file_type() != FileType::File => {
            trace.fail("commit", None);
            Err(FileError::Invalid)
        }
        Some(_) if conn.posix_rename => posix_rename(conn, trace, part, target).await,
        Some(_) => {
            let backup = temporary(dir, "bak");
            if let Err(e) = rename(conn, trace, target, &backup).await {
                // A lost reply may hide a rename that happened.
                let _ = rename(conn, trace, &backup, target).await;
                return Err(e);
            }
            if let Err(e) = rename(conn, trace, part, target).await {
                if rename(conn, trace, &backup, target).await.is_err() {
                    tracing::warn!("SFTP: the replaced file could only be kept as a backup");
                }
                return Err(e);
            }
            let removed = conn.raw.remove(backup).await;
            if conn.check(trace, "remove", removed).is_err() {
                tracing::warn!("SFTP: unable to remove the backup of a replaced file");
            }
            Ok(())
        }
    }
}

async fn finish(upload: &Upload, overwrite: bool, trace: &FileTrace) -> Result<(), FileError> {
    let conn = &upload.conn;
    if let Some(mode) = upload.mode {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode);
        let set = conn.raw.fsetstat(upload.handle.as_str(), attrs).await;
        conn.check(trace, "fsetstat", set)?;
    }
    let closed = conn.raw.close(upload.handle.as_str()).await;
    conn.check(trace, "close", closed)?;
    commit(upload, overwrite, trace).await
}

pub(super) async fn write<H: client::Handler + 'static>(
    service: Arc<Service<H>>,
    path: String,
    overwrite: bool,
    mut chunks: mpsc::Receiver<WriteChunk>,
    reply: FileReply<u64>,
    permit: OwnedSemaphorePermit,
    trace: FileTrace,
) {
    let result = async {
        let upload = open_upload(&service, &path, overwrite, &trace).await?;
        let received = service.or_stop(receive(&upload, &mut chunks, &trace)).await;
        // Committing, once started, is not interrupted.
        let result = match received {
            Ok(written) if !service.stop.is_cancelled() => {
                finish(&upload, overwrite, &trace).await.map(|()| written)
            }
            Ok(_) => Err(FileError::Cancelled),
            Err(e) => Err(e),
        };
        if result.is_err() {
            // The handle may already be closed; both failures are then expected.
            let conn = &upload.conn;
            let closed = conn.raw.close(upload.handle.as_str()).await;
            let _ = conn.check(&trace, "close", closed);
            let removed = conn.raw.remove(upload.part.as_str()).await;
            if conn.check(&trace, "remove", removed).is_err() {
                tracing::warn!("SFTP: unable to remove an unfinished upload");
            }
        }
        result
    }
    .await;
    if let Err(e) = &result {
        tracing::debug!("SFTP upload ended: {e}");
    }
    drop(permit);
    // The requester reads the reason as soon as it sees the chunks refused: answer first.
    let _ = reply.send(result);
    drop(chunks);
}
