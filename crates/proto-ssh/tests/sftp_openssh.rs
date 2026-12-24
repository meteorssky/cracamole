//! Interoperability with a real OpenSSH `sftp-server`, bridged into the in-process SSH server.
//! Skipped (and says so) when none is installed.

mod common;
#[path = "common/rig.rs"]
mod rig;

use common::sftp::Subsystem;
use common::Behaviour;
use guac_session::{FileError, FileKind};
use rig::*;
use std::path::PathBuf;

fn sftp_server() -> Option<PathBuf> {
    [
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
        "/usr/libexec/sftp-server",
        "C:/Program Files/Git/usr/lib/ssh/sftp-server.exe",
        "C:/Windows/System32/OpenSSH/sftp-server.exe",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

#[tokio::test]
async fn openssh_sftp_server_interoperates() {
    let Some(program) = sftp_server() else {
        eprintln!("SKIP: no sftp-server installed");
        return;
    };
    eprintln!("using {}", program.display());
    let dir = std::env::temp_dir().join(format!("cracamole-sftp-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir).unwrap();
    let rig = connect(
        Behaviour {
            sftp: Subsystem::Process {
                program,
                dir: dir.clone(),
            },
            ..Default::default()
        },
        &[],
    )
    .await;

    let root = rig.list(None).await.unwrap().path;
    let file = format!("{root}/a b\u{4E2D}.bin");
    let data: Vec<u8> = (0..3_000_000u64).map(common::sftp::synthetic).collect();
    assert_eq!(rig.put(&file, false, &data).await, Ok(3_000_000));
    assert_eq!(rig.put(&file, false, b"x").await, Err(FileError::Exists));
    assert_eq!(rig.download(&file).await.unwrap(), data);
    // The atomic replacement extension.
    assert_eq!(rig.put(&file, true, b"replaced").await, Ok(8));
    assert_eq!(rig.download(&file).await.unwrap(), b"replaced");

    let upload = rig.upload(&file, true).await;
    assert!(upload.send(&data).await);
    let Upload { chunks, reply } = upload;
    drop(chunks);
    assert_eq!(answer(reply).await, Err(FileError::Cancelled));

    // A file that appears during an upload is not replaced by OpenSSH's rename.
    let raced = format!("{root}/raced");
    let upload = rig.upload(&raced, false).await;
    assert!(upload.send(b"mine").await);
    wait_until("temporary file", || {
        std::fs::read_dir(&dir)
            .unwrap()
            .any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".part"))
    })
    .await;
    std::fs::write(dir.join("raced"), b"theirs").unwrap();
    assert_eq!(upload.finish().await, Err(FileError::Exists));
    assert_eq!(std::fs::read(dir.join("raced")).unwrap(), b"theirs");

    let listing = rig.list(Some(&root)).await.unwrap();
    let mut names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        ["a b\u{4E2D}.bin", "raced"],
        "no temporary files left"
    );
    assert!(listing.entries.iter().all(|e| e.kind == FileKind::File));
    assert_eq!(
        rig.stat(&format!("{root}/none")).await,
        Err(FileError::NotFound)
    );
    drop(rig);
    let _ = std::fs::remove_dir_all(&dir);
}
