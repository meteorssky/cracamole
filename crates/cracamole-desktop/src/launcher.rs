//! 預設的 Windows 桌面入口：啟動現代化的 GPUI 版（`desktop-gpui/`）。
//!
//! Win32 原生版是備援，執行檔為 `cracamole-desktop-win32`
//! （`cargo run -p cracamole-desktop --bin cracamole-desktop-win32`，或設定
//! `CRACAMOLE_DESKTOP_UI=win32` 後再執行本入口）。
//!
//! 本入口不處理任何帳密：管理員密碼等環境變數原樣傳給子程序，不記錄也不顯示。

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const GPUI_BINARY: &str = "cracamole-desktop-gpui";
const WIN32_BINARY: &str = "cracamole-desktop-win32";

fn gpui_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../desktop-gpui")
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// 啟動子程序並沿用其結束碼。
fn run(binary: &Path) -> ExitCode {
    match Command::new(binary).status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8),
        Err(error) => {
            eprintln!("無法啟動 {}：{error}", binary.display());
            ExitCode::FAILURE
        }
    }
}

/// 啟動 Win32 備援版：必須已建置在本入口旁邊。
fn run_win32() -> ExitCode {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.join(exe(WIN32_BINARY))));
    match sibling.filter(|path| path.exists()) {
        Some(path) => run(&path),
        None => {
            eprintln!(
                "找不到 Win32 備援版。請先建置：cargo build -p cracamole-desktop --bin {WIN32_BINARY} --locked"
            );
            ExitCode::FAILURE
        }
    }
}

/// 從 `cargo build --message-format=json` 的輸出取出指定 bin 的執行檔路徑。
fn built_executable(messages: &[u8], name: &str) -> Option<PathBuf> {
    messages
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact"
                && message["target"]["name"] == name
                && message["target"]["kind"][0] == "bin"
        })
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
}

/// 每次啟動都做增量建置，避免更新原始碼後仍執行舊版（元件樹很深，rustc 需要較大的堆疊）。
/// 執行檔位置以本次建置回報的為準，不假設輸出目錄（使用者可能設定了 `target-dir`）。
fn build_gpui(root: &Path) -> Option<PathBuf> {
    let mut command = Command::new("cargo");
    command
        .arg("build")
        .arg("--locked")
        .arg("--message-format=json-render-diagnostics")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .env("RUST_MIN_STACK", "536870912")
        // 相依套件的建置腳本與巨集會在編譯時執行，不可讓它們讀到管理員密碼。
        .env_remove("CRACAMOLE_ADMIN_PASSWORD");
    if !cfg!(debug_assertions) {
        command.arg("--release");
    }
    eprintln!("檢查並建置 GPUI 版（第一次約數分鐘）…");
    // 只擷取 stdout 的 JSON；進度與編譯診斷仍直接顯示在 stderr。
    let output = command.stderr(Stdio::inherit()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let binary = built_executable(&output.stdout, GPUI_BINARY);
    if binary.is_none() {
        eprintln!("cargo 未回報 {GPUI_BINARY} 的執行檔位置。");
    }
    binary
}

fn main() -> ExitCode {
    if !cfg!(windows) {
        eprintln!("桌面介面目前僅支援 Windows。");
        return ExitCode::FAILURE;
    }
    let forced_win32 =
        std::env::var("CRACAMOLE_DESKTOP_UI").is_ok_and(|v| v.eq_ignore_ascii_case("win32"));
    if forced_win32 || std::env::args().any(|arg| arg == "--win32") {
        return run_win32();
    }
    let Some(binary) = build_gpui(&gpui_root()) else {
        eprintln!(
            "GPUI 版建置失敗。可改用 Win32 備援版：cargo run -p cracamole-desktop --bin {WIN32_BINARY} --locked"
        );
        return ExitCode::FAILURE;
    };
    run(&binary)
}
