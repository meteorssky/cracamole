//! SFTP 檔案交換的真實端對端測試：chromium → 實際的 `cracamole-web` 執行檔 →
//! 行程內 SSH fixture → OpenSSH `sftp-server`。瀏覽器情境見 `tests/e2e/files-real.spec.js`。
//!
//! 需要 Node.js、`tests/e2e` 的 `npm ci`、Playwright chromium 與 OpenSSH `sftp-server`，
//! 因此預設忽略；缺任何一項時指定執行會失敗並說明原因，不會當作通過。
//!
//! ```sh
//! cargo test -p cracamole-web --test browser_files --locked -- --ignored --nocapture
//! ```
//!
//! `gib_` 案例實際傳輸 1 GiB 上傳與下載，系統暫存目錄需約 4 GiB 可用空間。

use russh::keys::PrivateKey;
use russh::server::{self, Auth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use std::{
    collections::HashMap,
    net::TcpListener as StdListener,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

const PASSWORD: &str = "fixture-admin-password-2026";
const HOST_KEY: &str = include_str!("../../proto-ssh/tests/fixtures/ed25519");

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
    .find(|path| path.is_file())
}

/// SSH 伺服器：密碼驗證、會回顯的 shell，以及接到 `sftp-server` 行程的 `sftp` 子系統。
#[derive(Clone)]
struct Ssh {
    program: PathBuf,
    /// `sftp-server` 的工作目錄，也就是瀏覽器看到的起始目錄。
    remote: PathBuf,
}

struct Connection {
    ssh: Ssh,
    channels: HashMap<ChannelId, Channel<Msg>>,
    /// 只有這個通道回顯；`sftp` 通道的資料同樣會經過 `data`。
    terminal: Option<ChannelId>,
}

impl server::Server for Ssh {
    type Handler = Connection;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Connection {
        Connection {
            ssh: self.clone(),
            channels: HashMap::new(),
            terminal: None,
        }
    }
}

impl server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "alice" && password == "secret" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // 終端機通道的輸入由 `data` 處理；留著 Channel 會讓它的佇列塞滿。
        self.channels.remove(&channel);
        self.terminal = Some(channel);
        session.channel_success(channel)?;
        session.data(channel, b"Welcome\r\n$ ".to_vec())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(mut stream) = (name == "sftp")
            .then(|| self.channels.remove(&channel))
            .flatten()
            .map(Channel::into_stream)
        else {
            return session.channel_failure(channel);
        };
        let mut child = tokio::process::Command::new(&self.ssh.program)
            .current_dir(&self.ssh.remote)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        session.channel_success(channel)?;
        let mut pipe = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut pipe).await;
            drop(child); // 行程要活到通道結束
        });
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.terminal == Some(channel) {
            session.data(channel, data.to_vec())?;
        }
        Ok(())
    }
}

fn e2e_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e")
}

/// 缺少依賴時回傳原因。
fn missing_dependency() -> Option<String> {
    if sftp_server().is_none() {
        return Some("找不到 OpenSSH sftp-server".into());
    }
    if !e2e_dir().join("node_modules/@playwright/test").is_dir() {
        return Some("尚未在 tests/e2e 執行 npm ci".into());
    }
    let probe = "process.exit(require('fs').existsSync(\
                 require('@playwright/test').chromium.executablePath()) ? 0 : 1)";
    match std::process::Command::new("node")
        .current_dir(e2e_dir())
        .args(["-e", probe])
        .status()
    {
        Ok(status) if status.success() => None,
        Ok(_) => Some("Playwright chromium 尚未安裝".into()),
        Err(error) => Some(format!("無法執行 node：{error}")),
    }
}

/// 兩個案例不可同時跑：大量傳輸會拖慢另一邊，記憶體數字也會失真。
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn run(grep: &str, big: bool) {
    let _turn = ONE_AT_A_TIME.lock().await;
    if let Some(reason) = missing_dependency() {
        panic!("SKIP（未執行，不算通過）：{reason}");
    }
    let program = sftp_server().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    let host_key = PrivateKey::from_openssh(HOST_KEY).unwrap();
    // known_hosts 欄位只要演算法與金鑰，不帶註解。
    let public = host_key.public_key().to_openssh().unwrap();
    let public = public
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ssh_port = listener.local_addr().unwrap().port();
    let config = Arc::new(server::Config {
        keys: vec![host_key],
        ..Default::default()
    });
    let mut ssh = Ssh {
        program,
        remote: remote.path().into(),
    };
    let ssh_task = tokio::spawn(async move {
        let _ = ssh.run_on_socket(config, &listener).await;
    });

    // 取得一個空閒埠號後交給服務。
    let web_port = StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log_path = data.path().join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut web = tokio::process::Command::new(env!("CARGO_BIN_EXE_cracamole-web"))
        .env("CRACAMOLE_ADMIN_USERNAME", "admin")
        .env("CRACAMOLE_ADMIN_PASSWORD", PASSWORD)
        .env("CRACAMOLE_HTTP_BIND", format!("127.0.0.1:{web_port}"))
        .env("CRACAMOLE_DATA_DIR", data.path().join("data"))
        .env("LOG_LEVEL", "info")
        .env_remove("CRACAMOLE_SECURE_COOKIE")
        .env_remove("CRACAMOLE_MAX_FILE_BYTES")
        .env_remove("CRACAMOLE_TRUSTED_PROXIES")
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .kill_on_drop(true)
        .spawn()
        .expect("啟動 cracamole-web");

    let mut playwright = tokio::process::Command::new("node");
    playwright
        .current_dir(e2e_dir())
        .args([
            "node_modules/@playwright/test/cli.js",
            "test",
            "files-real.spec.js",
            "--project=chromium",
            "--reporter=list",
            "--grep",
            grep,
        ])
        // 各案例各自的輸出目錄，Playwright 開始時會清空它。
        .arg(format!(
            "--output=test-results/files-{}",
            grep.trim_start_matches('@')
        ))
        .env("CRACAMOLE_URL", format!("http://127.0.0.1:{web_port}/"))
        .env("CRACAMOLE_FILES_SSH_PORT", ssh_port.to_string())
        .env("CRACAMOLE_FILES_SSH_KEY", public)
        .env("CRACAMOLE_FILES_REMOTE_DIR", remote.path())
        .env("CRACAMOLE_FILES_WEB_PID", web.id().unwrap().to_string())
        .kill_on_drop(true);
    if big {
        playwright.env("CRACAMOLE_FILES_BIG_BYTES", (1u64 << 30).to_string());
    }
    let status = tokio::time::timeout(Duration::from_secs(1500), playwright.status())
        .await
        .expect("瀏覽器測試逾時")
        .expect("無法啟動 Playwright");

    let _ = web.kill().await;
    ssh_task.abort();
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(status.success(), "瀏覽器測試失敗；服務日誌：\n{log}");
    // 檔案傳輸不得被當成工作階段卡住，也不得把檔名寫進日誌。
    for forbidden in [
        "did not acknowledge frames",
        "panicked",
        "e2e-upload",
        "e2e-download",
        ".cracamole-",
    ] {
        assert!(!log.contains(forbidden), "日誌出現 {forbidden}：\n{log}");
    }
    if !big {
        // 一次成功的上傳與一次被「代理」擋下的上傳，在服務日誌裡看得到。
        for expected in [
            "upload completed: bytes=",
            "browser upload report: upload-shrunk stage=chunk status=413 source=other",
            "browser upload report: upload-failed stage=chunk status=413 source=other",
        ] {
            assert!(log.contains(expected), "日誌缺少 {expected}：\n{log}");
        }
        eprintln!("--- server log ---\n{log}--- end of server log ---");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "需要 Node.js、Playwright chromium 與 OpenSSH sftp-server"]
async fn browser_sftp_end_to_end() {
    run("@daily", false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "實際傳輸 1 GiB；需要瀏覽器依賴與約 4 GiB 暫存空間"]
async fn gib_browser_sftp_upload_and_download() {
    run("@big", true).await;
}
