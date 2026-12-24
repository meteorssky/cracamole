//! 原生視窗：金鑰庫連線顯示不支援提示，且不連線、不改寫已存引用。
#![cfg(windows)]

use std::{net::TcpListener, os::windows::process::CommandExt, time::Duration};

#[tokio::test]
async fn native_key_vault_connection_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut command = tokio::process::Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/windows_key_vault.ps1"
        ))
        .args(["-Binary", env!("CARGO_BIN_EXE_cracamole-desktop-win32")])
        .args(["-Port", &listener.local_addr().unwrap().port().to_string()])
        .kill_on_drop(true);
    command.as_std_mut().creation_flags(0x08000000);
    let output = tokio::time::timeout(Duration::from_secs(90), command.output())
        .await
        .expect("GUI 測試逾時")
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
