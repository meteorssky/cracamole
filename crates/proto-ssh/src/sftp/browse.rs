//! Listing and stat.

use super::link::Conn;
use super::{path, Service};
use guac_session::{FileEntry, FileError, FileKind, FileReply, FileTrace, Listing};
use russh::client;
use russh_sftp::client::error::Error;
use russh_sftp::protocol::{FileAttributes, FileType, StatusCode};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::{timeout_at, Instant};
use tracing::Instrument;

const MAX_ENTRIES: usize = 10_000;
/// Total size of the names of one listing, so that huge names cannot replace huge counts.
const MAX_NAME_BYTES: usize = 4 * 1024 * 1024;
/// Replies read for one listing, against a server that never reports the end.
const MAX_BATCHES: usize = 20_000;
const LIST_LIMIT: Duration = Duration::from_secs(60);
/// Concurrent stats of symbolic link targets, and the time allowed for all of them.
const LINK_STATS: usize = 32;
const LINK_LIMIT: Duration = Duration::from_secs(20);

fn entry(name: String, attrs: &FileAttributes) -> FileEntry {
    FileEntry {
        operable: path::operable(&name),
        name,
        kind: match attrs.file_type() {
            FileType::Dir => FileKind::Directory,
            FileType::File => FileKind::File,
            _ => FileKind::Other,
        },
        size: attrs.size,
        modified: attrs.mtime.map(u64::from),
    }
}

pub(super) async fn stat<H: client::Handler + 'static>(
    service: &Service<H>,
    path: String,
    trace: &FileTrace,
) -> Result<FileEntry, FileError> {
    let path = path::validate(&path).inspect_err(|_| trace.fail("path", None))?;
    let conn = service.conn(trace).await?;
    let attrs = conn.check(
        trace,
        "stat",
        service
            .or_stop(async { Ok(conn.raw.stat(path).await) })
            .await?,
    )?;
    Ok(entry(path::name(path).to_string(), &attrs.attrs))
}

pub(super) async fn list<H: client::Handler + 'static>(
    service: &Service<H>,
    requested: Option<String>,
    reply: &FileReply<Listing>,
    trace: &FileTrace,
) -> Result<Listing, FileError> {
    let requested = match requested.as_deref().or(service.options.root.as_deref()) {
        Some(p) => path::validate(p).inspect_err(|_| trace.fail("path", None))?,
        None => ".",
    };
    let conn = service.conn(trace).await?;
    let real = conn.check(trace, "realpath", conn.raw.realpath(requested).await)?;
    let real = real.files.into_iter().next().ok_or(FileError::Failed)?;
    let real = path::validate(&real.filename)
        .map_err(|_| FileError::Failed)?
        .to_string();
    let handle = conn
        .check(trace, "list", conn.raw.opendir(real.as_str()).await)?
        .handle;
    let give_up = || service.stop.is_cancelled() || reply.is_closed();
    let read = read_entries(&conn, &handle, &give_up, trace).await;
    // Closed however the reading ended.
    let _ = conn.check(trace, "close", conn.raw.close(handle).await);
    let (mut entries, links, truncated) = read?;
    service
        .or_stop(async {
            resolve_links(&conn, &real, &mut entries, links, trace).await;
            Ok(())
        })
        .await?;
    Ok(Listing {
        path: real,
        entries,
        truncated,
        can_upload: service.options.can_upload,
        can_download: service.options.can_download,
    })
}

/// The entries, the indices of the symbolic links among them and whether some were left out.
async fn read_entries(
    conn: &Conn,
    handle: &str,
    give_up: &(dyn Fn() -> bool + Sync),
    trace: &FileTrace,
) -> Result<(Vec<FileEntry>, Vec<usize>, bool), FileError> {
    let mut entries = Vec::new();
    let mut links = Vec::new();
    let mut name_bytes = 0;
    let deadline = Instant::now() + LIST_LIMIT;
    for _ in 0..MAX_BATCHES {
        if give_up() {
            return Err(FileError::Cancelled);
        }
        if Instant::now() >= deadline {
            break;
        }
        let batch = match conn.raw.readdir(handle).await {
            Err(Error::Status(s)) if s.status_code == StatusCode::Eof => {
                return Ok((entries, links, false))
            }
            batch => conn.check(trace, "list", batch)?,
        };
        for file in batch.files {
            if matches!(file.filename.as_str(), "" | "." | "..") {
                continue;
            }
            name_bytes += file.filename.len();
            if entries.len() == MAX_ENTRIES || name_bytes > MAX_NAME_BYTES {
                return Ok((entries, links, true));
            }
            if file.attrs.file_type() == FileType::Symlink {
                links.push(entries.len());
                // Unknown until the target has been looked at.
                let mut link = entry(file.filename, &FileAttributes::empty());
                link.modified = file.attrs.mtime.map(u64::from);
                entries.push(link);
            } else {
                entries.push(entry(file.filename, &file.attrs));
            }
        }
    }
    Ok((entries, links, true))
}

/// Describe each link by its target; one that cannot be followed stays `Other`.
async fn resolve_links(
    conn: &Arc<Conn>,
    dir: &str,
    entries: &mut [FileEntry],
    links: Vec<usize>,
    trace: &FileTrace,
) {
    let deadline = Instant::now() + LINK_LIMIT;
    let mut pending = links.into_iter().filter(|&i| entries[i].operable);
    let mut stats = JoinSet::new();
    let mut resolved = Vec::new();
    loop {
        while stats.len() < LINK_STATS {
            let Some(i) = pending.next() else { break };
            let (conn, target) = (conn.clone(), path::join(dir, &entries[i].name));
            let trace = trace.clone();
            stats.spawn(
                async move { (i, conn.check(&trace, "stat", conn.raw.stat(target).await)) }
                    .in_current_span(),
            );
        }
        match timeout_at(deadline, stats.join_next()).await {
            Ok(Some(Ok((i, Ok(attrs))))) => resolved.push((i, attrs.attrs)),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    drop(pending);
    for (i, attrs) in resolved {
        let name = std::mem::take(&mut entries[i].name);
        entries[i] = entry(name, &attrs);
    }
}
