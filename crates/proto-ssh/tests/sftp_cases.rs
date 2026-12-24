//! SFTP file exchange through the session's file channel.

mod common;
#[path = "common/rig.rs"]
mod rig;

use common::sftp::{Node, Subsystem, HOME};
use common::Behaviour;
use guac_session::{FileError, FileKind};
use rig::*;
use sha1::{Digest, Sha1};
use std::time::{Duration, Instant};

use common::sftp::Fs;

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| common::sftp::synthetic(i as u64) ^ seed)
        .collect()
}

fn home(name: &str) -> String {
    format!("{HOME}/{name}")
}

#[tokio::test]
async fn listing_describes_entries_links_and_unsafe_names() {
    let fs = Fs::default();
    fs.file(&home("plain"), b"abc");
    fs.file(&home("back\\slash"), b"");
    fs.add(home("sub"), Node::Dir, 0o755);
    fs.add(home("pipe"), Node::Fifo, 0o644);
    fs.add(home("to-file"), Node::Link(b"plain".to_vec()), 0o777);
    fs.add(home("to-dir"), Node::Link(b"sub".to_vec()), 0o777);
    fs.add(home("dangling"), Node::Link(b"/nowhere".to_vec()), 0o777);
    let mut latin1 = format!("{HOME}/caf").into_bytes();
    latin1.push(0xE9);
    fs.add(latin1, Node::File(vec![1]), 0o644);
    let rig = connect(fake(&fs), &[]).await;

    let listing = rig.list(None).await.unwrap();
    assert_eq!(listing.path, HOME);
    assert!(!listing.truncated && listing.can_upload && listing.can_download);
    let mut seen: Vec<_> = listing
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e.kind, e.size, e.operable))
        .collect();
    seen.sort_by_key(|e| e.0);
    use FileKind::{Directory, File, Other};
    assert_eq!(
        seen,
        [
            ("back\\slash", File, Some(0), true),
            ("caf\u{FFFD}", File, Some(1), false),
            ("dangling", Other, None, true),
            ("pipe", Other, Some(0), true),
            ("plain", File, Some(3), true),
            ("sub", Directory, Some(0), true),
            ("to-dir", Directory, Some(0), true),
            ("to-file", File, Some(3), true),
        ]
    );
    assert!(listing
        .entries
        .iter()
        .all(|e| e.modified == Some(1_700_000_000)));

    assert_eq!(
        rig.list(Some("//home/./alice/sub/..")).await.unwrap().path,
        HOME
    );
    let entry = rig.stat(&home("to-dir")).await.unwrap();
    assert_eq!((entry.name.as_str(), entry.kind), ("to-dir", Directory));
    assert_eq!(rig.stat("/").await.unwrap().name, "/");
    assert_eq!(rig.stat(&home("none")).await, Err(FileError::NotFound));
    assert_eq!(
        rig.list(Some(&home("plain"))).await,
        Err(FileError::NotFound)
    );
    for bad in [
        "relative".to_string(),
        "/a\0b".to_string(),
        format!("/{}", "a".repeat(4096)),
    ] {
        assert_eq!(rig.list(Some(&bad)).await, Err(FileError::Invalid));
        assert_eq!(rig.stat(&bad).await, Err(FileError::Invalid));
        assert_eq!(rig.open(&bad).await.err(), Some(FileError::Invalid));
        assert_eq!(rig.put(&bad, false, b"x").await, Err(FileError::Invalid));
    }
    assert_eq!(fs.lock().open_handles, 0);
    assert_eq!(rig.srv.rec.lock().unwrap().sftp_started, 1);
}

#[tokio::test]
async fn the_configured_root_is_only_the_starting_directory() {
    let fs = Fs::default();
    fs.add("/srv", Node::Dir, 0o755);
    fs.file("/srv/inside", b"1");
    let rig = connect(fake(&fs), &[("sftp-root-directory", "/srv")]).await;
    assert_eq!(rig.list(None).await.unwrap().path, "/srv");
    assert_eq!(rig.list(Some("/home")).await.unwrap().path, "/home");

    let rig = connect(fake(&fs), &[("sftp-root-directory", "srv")]).await;
    assert_eq!(rig.list(None).await, Err(FileError::Invalid));
    assert_eq!(rig.list(Some("/srv")).await.unwrap().path, "/srv");
}

#[tokio::test]
async fn long_listings_are_truncated_and_the_handle_is_closed() {
    let fs = Fs::default();
    for i in 0..10_005 {
        fs.file(&home(&format!("f{i:05}")), b"");
    }
    // Many links must not be followed one at a time.
    for i in 0..500 {
        fs.add(
            home(&format!("a{i:03}")),
            Node::Link(b"f00000".to_vec()),
            0o777,
        );
    }
    let rig = connect(fake(&fs), &[]).await;
    let listing = rig.list(None).await.unwrap();
    assert!(listing.truncated);
    assert_eq!(listing.entries.len(), 10_000);
    assert!(listing
        .entries
        .iter()
        .all(|e| e.kind == FileKind::File && e.name != "." && e.name != ".."));
    assert_eq!(fs.lock().open_handles, 0);
}

#[tokio::test]
async fn large_transfers_arrive_intact() {
    let fs = Fs::default();
    let data = pattern(40 << 20, 7);
    fs.file(&home("down"), &data);
    let rig = connect(fake(&fs), &[]).await;

    let started = Instant::now();
    let got = rig.download(&home("down")).await.unwrap();
    let down = started.elapsed();
    assert_eq!(Sha1::digest(&got), Sha1::digest(&data));

    let started = Instant::now();
    let written = rig.put(&home("up"), false, &data).await.unwrap();
    eprintln!("40 MiB: download {down:?}, upload {:?}", started.elapsed());
    assert_eq!(written, data.len() as u64);
    assert_eq!(
        Sha1::digest(fs.data(&home("up")).unwrap()),
        Sha1::digest(&data)
    );

    assert_eq!(rig.put(&home("empty"), false, b"").await, Ok(0));
    assert_eq!(rig.download(&home("empty")).await.unwrap(), b"");
    assert_eq!(fs.lock().open_handles, 0);
    assert_eq!(fs.leftovers(), Vec::<String>::new());
}

#[tokio::test]
async fn only_regular_files_can_be_downloaded() {
    let fs = Fs::default();
    fs.add(home("pipe"), Node::Fifo, 0o644);
    let rig = connect(fake(&fs), &[]).await;
    for path in [home("pipe"), HOME.to_string()] {
        assert_eq!(rig.open(&path).await.err(), Some(FileError::Invalid));
    }
    assert_eq!(
        rig.open(&home("none")).await.err(),
        Some(FileError::NotFound)
    );
}

#[tokio::test]
async fn a_download_that_cannot_be_completed_ends_with_an_error() {
    let fs = Fs::default();
    fs.add(home("big"), Node::Synthetic(8 << 20), 0o644);
    let rig = connect(fake(&fs), &[]).await;

    fs.lock().eof_at = Some(1 << 20);
    assert_eq!(rig.download(&home("big")).await, Err(FileError::Failed));
    fs.lock().eof_at = None;
    fs.lock().error_at = Some(1 << 20);
    assert_eq!(rig.download(&home("big")).await, Err(FileError::Failed));
    wait_until("handles closed", || fs.lock().open_handles == 0).await;
}

/// An upload that has reached the server but is not finished.
async fn started_upload(rig: &Rig, fs: &Fs, path: &str) -> Upload {
    let upload = rig.upload(path, true).await;
    assert!(upload.send(&pattern(1 << 20, 3)).await);
    wait_until("temporary file", || !fs.leftovers().is_empty()).await;
    upload
}

fn assert_untouched(fs: &Fs) {
    assert_eq!(fs.data(&home("keep")).unwrap(), b"original");
    assert_eq!(fs.leftovers(), Vec::<String>::new());
}

#[tokio::test]
async fn an_aborted_upload_leaves_the_original() {
    let fs = Fs::default();
    fs.file(&home("keep"), b"original");
    let rig = connect(fake(&fs), &[]).await;
    let Upload { chunks, reply } = started_upload(&rig, &fs, &home("keep")).await;
    drop(chunks);
    assert_eq!(answer(reply).await, Err(FileError::Cancelled));
    assert_untouched(&fs);
}

#[tokio::test]
async fn the_end_of_a_session_removes_unfinished_uploads_first() {
    for how in [
        "client disconnect",
        "server shutdown",
        "client gone",
        "shell exit",
    ] {
        let fs = Fs::default();
        fs.file(&home("keep"), b"original");
        fs.add(home("big"), Node::Synthetic(32 << 20), 0o644);
        // Slow enough that writes are still in flight when the session ends.
        fs.lock().write_delay = Duration::from_millis(5);
        let mut rig = connect(fake(&fs), &[]).await;
        let upload = started_upload(&rig, &fs, &home("keep")).await;
        let mut read = rig.open(&home("big")).await.unwrap();
        read.chunks.recv().await.unwrap().unwrap();

        match how {
            "client disconnect" => rig.disconnect().await,
            "server shutdown" => rig.shutdown.cancel(),
            "client gone" => {
                let (nothing, _) = tokio::io::duplex(1);
                drop(std::mem::replace(
                    &mut rig.client,
                    guac_testkit::SimClient::new(nothing),
                ));
            }
            _ => {
                for c in "exit\r".chars() {
                    let key = if c == '\r' { 0xFF0D } else { c as u32 };
                    for pressed in ["1", "0"] {
                        rig.client
                            .send(guac_protocol::Instruction::new(
                                "key",
                                [key.to_string(), pressed.to_string()],
                            ))
                            .await
                            .unwrap();
                    }
                }
            }
        }
        let result = tokio::time::timeout(SOON, &mut rig.server)
            .await
            .expect(how)
            .unwrap();
        if how != "client gone" {
            result.expect(how);
        }
        // No waiting: the cleanup is over when the session is.
        assert_untouched(&fs);

        let mut last = None;
        while let Some(chunk) = tokio::time::timeout(SOON, read.chunks.recv())
            .await
            .expect(how)
        {
            last = Some(chunk);
        }
        assert_eq!(last, Some(Err(FileError::Cancelled)), "{how}");
        assert_eq!(
            answer(upload.reply).await,
            Err(FileError::Cancelled),
            "{how}"
        );
    }
}

#[tokio::test]
async fn an_idle_session_ends_promptly() {
    let fs = Fs::default();
    let mut rig = connect(fake(&fs), &[]).await;
    rig.list(None).await.unwrap();
    rig.disconnect().await;
    let took = rig.ended().await;
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[tokio::test]
async fn a_session_that_never_logged_in_ends_promptly() {
    let fs = Fs::default();
    // An empty password makes the client prompt for one.
    let mut rig = connect(fake(&fs), &[("password", "")]).await;
    rig.pump(Duration::from_millis(500)).await;
    rig.disconnect().await;
    let took = rig.ended().await;
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert!(rig.files.is_closed());
}

#[tokio::test]
async fn overwrite_must_be_asked_for_and_never_wins_a_race_without_it() {
    let fs = Fs::default();
    fs.file(&home("keep"), b"original");
    let rig = connect(fake(&fs), &[]).await;
    assert_eq!(
        rig.put(&home("keep"), false, b"new").await,
        Err(FileError::Exists)
    );
    assert_eq!(fs.data(&home("keep")).unwrap(), b"original");

    let upload = rig.upload(&home("fresh"), false).await;
    assert!(upload.send(b"mine").await);
    wait_until("temporary file", || !fs.leftovers().is_empty()).await;
    fs.file(&home("fresh"), b"theirs");
    assert_eq!(upload.finish().await, Err(FileError::Exists));
    assert_eq!(fs.data(&home("fresh")).unwrap(), b"theirs");
    assert_eq!(fs.leftovers(), Vec::<String>::new());

    assert_eq!(
        rig.put(&home("none/x"), false, b"new").await,
        Err(FileError::NotFound)
    );
    // Overwriting something that does not exist simply creates it.
    assert_eq!(rig.put(&home("other"), true, b"new").await, Ok(3));
    assert_eq!(fs.data(&home("other")).unwrap(), b"new");
}

#[tokio::test]
async fn overwriting_keeps_permissions_and_links() {
    for posix in [true, false] {
        let fs = Fs::default();
        fs.lock().no_posix_rename = !posix;
        fs.add(home("secret"), Node::File(b"original".to_vec()), 0o600);
        fs.add(home("tool"), Node::File(b"original".to_vec()), 0o4751);
        fs.add(home("link"), Node::Link(b"secret".to_vec()), 0o777);
        fs.add(home("sub"), Node::Dir, 0o755);
        fs.add(home("to-dir"), Node::Link(b"sub".to_vec()), 0o777);
        let rig = connect(fake(&fs), &[]).await;

        assert_eq!(rig.put(&home("tool"), true, b"v2").await, Ok(2));
        assert_eq!(fs.data(&home("tool")).unwrap(), b"v2", "posix {posix}");
        assert_eq!(fs.mode(&home("tool")), 0o4751);

        assert_eq!(rig.put(&home("link"), true, b"through").await, Ok(7));
        assert_eq!(fs.data(&home("secret")).unwrap(), b"through");
        assert_eq!(fs.mode(&home("secret")), 0o600);
        assert!(matches!(
            fs.lock().nodes[home("link").as_bytes()].node,
            Node::Link(_)
        ));
        for target in [home("sub"), home("to-dir")] {
            assert_eq!(rig.put(&target, true, b"no").await, Err(FileError::Invalid));
        }
        assert_eq!(fs.leftovers(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_failed_replacement_without_posix_rename_restores_the_original() {
    // 1: moving the original aside fails. 2: moving the new file into place fails.
    for failing in [1, 2] {
        let fs = Fs::default();
        fs.lock().no_posix_rename = true;
        fs.lock().failing_renames.insert(failing);
        fs.file(&home("keep"), b"original");
        let rig = connect(fake(&fs), &[]).await;
        assert_eq!(
            rig.put(&home("keep"), true, b"new").await,
            Err(FileError::Failed),
            "{failing}"
        );
        assert_untouched(&fs);
    }
}

#[tokio::test]
async fn disabled_directions_are_forbidden() {
    let fs = Fs::default();
    fs.file(&home("keep"), b"original");
    for (param, upload, download) in [
        ("sftp-disable-upload", false, true),
        ("read-only", false, true),
        ("sftp-disable-download", true, false),
    ] {
        let rig = connect(fake(&fs), &[(param, "true")]).await;
        let listing = rig.list(None).await.unwrap();
        assert_eq!(
            (listing.can_upload, listing.can_download),
            (upload, download),
            "{param}"
        );
        let put = rig.put(&home(param), false, b"x").await;
        assert_eq!(put.is_ok(), upload, "{param}");
        let got = rig.download(&home("keep")).await;
        assert_eq!(got.is_ok(), download, "{param}");
        for e in [put.err(), got.err()].into_iter().flatten() {
            assert_eq!(e, FileError::Forbidden);
        }
    }
    assert_eq!(fs.leftovers(), Vec::<String>::new());
}

#[tokio::test]
async fn a_fifth_transfer_is_busy_while_browsing_still_works() {
    let fs = Fs::default();
    fs.add(home("big"), Node::Synthetic(8 << 20), 0o644);
    let rig = connect(fake(&fs), &[]).await;
    // Two stalled downloads and two idle uploads occupy every slot.
    let first = rig.open(&home("big")).await.unwrap();
    let _second = rig.open(&home("big")).await.unwrap();
    let _third = started_upload(&rig, &fs, &home("a")).await;
    let _fourth = rig.upload(&home("b"), false).await;

    assert_eq!(rig.open(&home("big")).await.err(), Some(FileError::Busy));
    assert_eq!(rig.put(&home("c"), false, b"x").await, Err(FileError::Busy));
    assert!(rig.list(None).await.is_ok());
    assert!(rig.stat(&home("big")).await.is_ok());

    drop(first);
    let mut freed = None;
    for _ in 0..100 {
        freed = Some(rig.put(&home("c"), false, b"x").await);
        if freed != Some(Err(FileError::Busy)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(freed, Some(Ok(1)));
}

#[tokio::test]
async fn a_refused_subsystem_spares_the_terminal_and_can_be_retried() {
    let fs = Fs::default();
    fs.lock().refuse = true;
    let mut rig = connect(fake(&fs), &[]).await;
    assert_eq!(rig.list(None).await, Err(FileError::Unavailable));
    rig.echo().await;
    wait_until("refused channel closed", || {
        rig.srv.rec.lock().unwrap().channels_closed == 1
    })
    .await;
    fs.lock().refuse = false;
    assert!(rig.list(None).await.is_ok());
    assert_eq!(
        rig.srv.rec.lock().unwrap().auth_methods_tried,
        ["none", "password"]
    );
}

#[tokio::test]
async fn a_silent_or_late_server_is_given_up_on_and_the_channel_closed() {
    for subsystem in [
        Subsystem::Silent,
        Subsystem::LateOpen(Duration::from_secs(12)),
    ] {
        let mut rig = connect(
            Behaviour {
                sftp: subsystem,
                ..Default::default()
            },
            &[],
        )
        .await;
        let started = Instant::now();
        assert_eq!(rig.list(None).await, Err(FileError::Unavailable));
        assert!(started.elapsed() < Duration::from_secs(14));
        rig.echo().await;
        wait_until("channel closed", || {
            rig.srv.rec.lock().unwrap().channels_closed == 1
        })
        .await;
        rig.echo().await;
    }
}

#[tokio::test]
async fn without_enable_sftp_the_channel_closes_at_once() {
    let fs = Fs::default();
    let mut rig = connect(fake(&fs), &[("enable-sftp", "false")]).await;
    tokio::time::timeout(Duration::from_secs(2), rig.files.closed())
        .await
        .expect("file channel still open");
    rig.echo().await;
    assert_eq!(rig.srv.rec.lock().unwrap().channels_requested, 1);
}

fn stats(mut samples: Vec<Duration>) -> (Duration, Duration) {
    samples.sort();
    (samples[samples.len() / 2], *samples.last().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_echo_stays_responsive_during_transfers() {
    let fs = Fs::default();
    fs.lock().sink = true;
    fs.add(home("big"), Node::Synthetic(1 << 30), 0o644);
    let mut rig = connect(fake(&fs), &[]).await;
    rig.pump(Duration::from_millis(500)).await;
    let mut idle = Vec::new();
    for _ in 0..30 {
        idle.push(rig.echo().await);
    }

    // Two endless downloads and two endless uploads.
    let moved = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut jobs = tokio::task::JoinSet::new();
    for i in 0..2 {
        let mut read = rig.open(&home("big")).await.unwrap();
        let count = moved.clone();
        jobs.spawn(async move {
            while let Some(Ok(chunk)) = read.chunks.recv().await {
                count.fetch_add(chunk.len() as u64, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let upload = rig.upload(&home(&format!("up{i}")), false).await;
        let count = moved.clone();
        jobs.spawn(async move {
            let data = vec![0u8; 1 << 20];
            while upload.send(&data).await {
                count.fetch_add(data.len() as u64, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }
    wait_until("transfers flowing", || {
        moved.load(std::sync::atomic::Ordering::Relaxed) > 8 << 20
    })
    .await;
    let (before, started) = (
        moved.load(std::sync::atomic::Ordering::Relaxed),
        Instant::now(),
    );
    let mut busy = Vec::new();
    for _ in 0..30 {
        busy.push(rig.echo().await);
    }
    let rate = (moved.load(std::sync::atomic::Ordering::Relaxed) - before) as f64
        / started.elapsed().as_secs_f64()
        / (1 << 20) as f64;
    let (idle, busy) = (stats(idle), stats(busy));
    eprintln!(
        "echo median/max: idle {:?}/{:?}, with 4 transfers {:?}/{:?}; {rate:.1} MiB/s; {} {}",
        idle.0,
        idle.1,
        busy.0,
        busy.1,
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    assert!(busy.0 < Duration::from_secs(1) && busy.1 < Duration::from_secs(5));
}
