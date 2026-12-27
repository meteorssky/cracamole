# <img src="web/logo-emblem.png" alt="cracamole logo" width="44" height="44" align="top"> cracamole

> **無 Java、單一執行檔的瀏覽器遠端連線工作台（SSH / Telnet / RDP / VNC）**

`cracamole`（**Crab** 🦀 + **Guacamole** 🥑）是以純 Rust 重新實作的無客戶端遠端存取系統，致敬 **[Apache Guacamole™](https://guacamole.apache.org/)**。目前聚焦**單一管理員**的日常運維：登入驗證、連線設定本機保存（新增／編輯／刪除），並直接在瀏覽器操作 SSH、Telnet、RDP 與 VNC（含 macOS 螢幕共享）。

沿用 Guacamole 串流指令協定與前端畫布渲染，但**移除 Java、Tomcat、外部資料庫與前端打包工具鏈**：前端靜態資產（HTML / CSS / 原生 ES Modules）編譯期內嵌進 `cracamole-web`，同行程內啟動僅綁定 `127.0.0.1:0` 的私有 guacd；對外只開一個 HTTP / WebSocket 埠。

## 架構

```mermaid
flowchart LR
  Browser["瀏覽器<br>(原生 ES Modules)"] <-- "HTTP / WebSocket :8080" --> RP["HTTPS Reverse Proxy<br>(選配)"]
  RP --> Axum
  subgraph Process["cracamole-web 單一行程"]
    Axum["Axum：Session / CSRF / 限流 / 靜態資產"] --> Store["連線庫 connections.json"]
    Axum -- "loopback" --> Daemon["內嵌 guacd"]
    Daemon --> SSH["proto-ssh"]
    Daemon --> Telnet["proto-telnet"]
    Daemon --> RDP["proto-rdp"]
    Daemon --> VNC["proto-vnc"]
  end
  SSH --> T1["SSH :22"]
  Telnet --> T2["Telnet :23"]
  RDP --> T3["RDP :3389"]
  VNC --> T4["VNC :5900"]
```

- **零外部協定埠暴露**：WebSocket tunnel 必須先通過 Cookie Session 與同源檢查，機密參數由伺服器端注入，瀏覽器拿不到密碼或私鑰。
- **零執行期外部依賴**：靜態資產以 `include_bytes!` 編入，使用內容雜湊版本路徑與長期快取；Node.js 僅用於開發期 E2E 測試。

### Crates

| Crate | 職責 |
|---|---|
| `cracamole-web` | 正式部署入口：Axum 服務、Argon2id 驗證、連線 CRUD、主機身分探測、內嵌資產、私有 guacd 生命週期 |
| `cracamole-store` | 管理員驗證、連線設定驗證與保存（Web 與桌面版共用） |
| `cracamole-desktop` | Windows 原生版（Win32 備援）與 GPUI 啟動器 |
| `guacd` | 線路協定路由與外掛註冊表 |
| `proto-ssh` | SSH（`russh`）：密碼／私鑰、嚴格 `known_hosts`、PTY 縮放、剪貼簿 |
| `proto-telnet` | Telnet 狀態機與自動登入 |
| `proto-rdp` | RDP（`IronRDP`）：NLA/TLS、憑證指紋釘選、動態縮放、文字剪貼簿 |
| `proto-vnc` | VNC（RFB 3.3/3.7/3.8），優先支援 macOS ARD 驗證 |
| `guac-terminal` / `guac-display` / `guac-session` / `guac-protocol` | 終端機模擬、顯示圖層、工作階段迴圈、協定編解碼 |
| `guac-testkit` | 測試輔助（僅 dev-dependency） |

## 快速開始

### Docker Compose

以下以 Ubuntu 24.04 為例，所有指令都在目標主機的終端機依序執行（非 root 帳號請保留 `sudo`）。

**1. 安裝前置套件**（已安裝可略過）

```sh
sudo apt-get update
sudo apt-get install -y git docker.io docker-compose-v2 openssl
```

**2. 取得專案**

主機目錄統一放在 `/opt/cracamole/`，備份只需 `data/` 與 `.env`：

```
/opt/cracamole/
├── app/    原始碼（含 docker/compose.yml）
├── data/   連線庫 connections.json（容器內 /data，需屬於 UID 1000、權限 0700）
└── .env    部署設定（權限 0600）
```

```sh
sudo mkdir -p /opt/cracamole
sudo git clone https://github.com/meteorssky/cracamole.git /opt/cracamole/app
```

**3. 建立資料目錄與設定檔**

```sh
cd /opt/cracamole
sudo install -d -m 0700 -o 1000 -g 1000 data
sudo install -m 0600 app/.env.example .env
# 產生隨機管理員密碼（可改用自己的，至少 12 字元）
sudo sed -i "s|^CRACAMOLE_ADMIN_PASSWORD=.*|CRACAMOLE_ADMIN_PASSWORD=$(openssl rand -base64 24 | tr -d '/+=')|" .env
```

`.env` 內容說明（可用 `sudo nano .env` 修改，查看密碼：`sudo cat .env`）：

```dotenv
CRACAMOLE_ADMIN_USERNAME=admin
CRACAMOLE_ADMIN_PASSWORD=<上一步產生的密碼>
CRACAMOLE_HOST_DATA_DIR=/opt/cracamole/data
# 發布位址：預設 127.0.0.1（僅本機）；區網直連請改為本機 IP（明文 HTTP，僅限可信內網）
CRACAMOLE_PUBLISH_ADDR=127.0.0.1
```

**4. 建置並啟動**（必須在 `/opt/cracamole` 執行，也就是 `app/` 的上一層）

```sh
cd /opt/cracamole
sudo docker compose -p cracamole --env-file .env -f app/docker/compose.yml up -d --build --wait
```

首次建置需下載依賴並編譯，約需數分鐘。完成後 `sudo docker compose -p cracamole --env-file .env -f app/docker/compose.yml ps` 應顯示 `healthy`。Compose 預設從 compose 檔所在目錄讀 `.env`，因此必須明確加上 `--env-file .env`。

**5. 登入**

開啟 <http://localhost:8080/>（區網則為 `http://<CRACAMOLE_PUBLISH_ADDR>:8080/`），以 `.env` 的帳號與密碼登入。

**更新版本**

> **升級注意：** 若你是用網域名稱（含區網主機名稱如 `nas.local`）或透過反向代理開啟本服務，**升級前必須先在 `.env` 設定 `CRACAMOLE_ALLOWED_HOSTS`**，否則升級後頁面會回 `421`。以 `localhost` 或 IP 位址開啟不需設定。使用自訂的 compose 檔時，也要把這個變數傳進容器。詳見「[Host 檢查](#host-檢查)」。
>
> 用下方的 `deploy.sh` 部署時，還要先更新主機上的 `compose.yml`（README 的目錄結構為 `cd /opt/cracamole/app && sudo git pull`）：腳本只更換程式映像，舊的 `compose.yml` 不會把這個變數傳進容器。`/health` 不受 Host 檢查限制，因此漏設時腳本仍會顯示部署成功、不會自動回退；部署後請以平常使用的網址開啟頁面確認。

```sh
cd /opt/cracamole/app && sudo git pull
cd /opt/cracamole
sudo docker compose -p cracamole --env-file .env -f app/docker/compose.yml up -d --build --wait
```

容器以非特權使用者、唯讀根檔案系統、`cap_drop: [ALL]` 執行；連線設定以 bind mount 存於 `CRACAMOLE_HOST_DATA_DIR`。目標主機名稱由容器內解析，`localhost` 指容器本身。

### 以預編譯檔部署

推送 `v*` 標籤後，[`release.yml`](.github/workflows/release.yml) 會編譯 x86_64 Linux 執行檔並發布到 GitHub Releases。部署主機只下載、核對 SHA-256、打包成映像並重啟，不需編譯：

```sh
# 開發機
git tag v0.1.1 && git push origin v0.1.1
# 部署主機：在含 .env 的部署目錄執行（上述 app/ 結構），等 release 流程完成後執行
cd /opt/cracamole
sudo sh app/scripts/deploy.sh v0.1.1
```

腳本也支援原始碼直接放在部署目錄的結構（`docker/compose.yml`，專案名 `docker`）。compose 檔旁若有 `compose.lan.yml` 會一併套用。新版未通過健康檢查時自動回退到部署前的映像；要主動回退，指定舊版本標籤再執行一次。主機需有 `curl`。

### 本機執行

```powershell
$env:CRACAMOLE_ADMIN_PASSWORD = 'replace-with-your-own-long-password'
cargo run --locked -p cracamole-web
```

預設監聽 <http://127.0.0.1:8080/>，資料存於 `./data/connections.json`。Windows 若遇增量連結錯誤，先設 `$env:CARGO_INCREMENTAL='0'`。

### 對外部署（HTTPS 反向代理）

`cracamole-web` 不終止 TLS。請維持綁定 `127.0.0.1:8080`，前方放支援 WebSocket 的 Nginx／Caddy，並在 `.env` 加入：

```dotenv
CRACAMOLE_SECURE_COOKIE=true
# 瀏覽器網址列的主機名稱（不含 https://、連接埠或路徑）；逗號分隔多個
CRACAMOLE_ALLOWED_HOSTS=cracamole.example.com
# cracamole-web 實際看到的代理 peer IP（宿主機 Nginx → 容器時通常是 Docker bridge gateway，如 172.18.0.1）
CRACAMOLE_TRUSTED_PROXIES=127.0.0.1,::1
```

代理須：保留 `Host` 與 `Origin`、支援 WebSocket 升級、將 `X-Real-IP` 覆寫為直連客戶端 IP。未設定 `CRACAMOLE_TRUSTED_PROXIES` 時，所有使用者會共用同一個登入限流額度；此時若登入請求帶有 `X-Real-IP`／`X-Forwarded-For`，服務會記一次警告。

> **升級注意：** 以網域或反向代理使用的既有部署，升級前必須先設定 `CRACAMOLE_ALLOWED_HOSTS`，否則所有頁面與 API 會回 `421`。

`CRACAMOLE_SECURE_COOKIE=true` 時，登入與狀態變更只接受 `https` 的 `Origin`，因此無法再以 `http://` 直接開啟服務登入。下列 Nginx 範例適用預設的 443 連接埠；HTTPS 使用其他連接埠時，`Host` 須改用 `$http_host`。

#### Host 檢查

為防止 DNS rebinding，`/health` 以外的所有請求只接受 `Host` 是 `localhost`、IP 位址（IPv4 或 `[IPv6]`），或 `CRACAMOLE_ALLOWED_HOSTS` 列出的名稱（不分大小寫，忽略連接埠與結尾的點；子網域要各自列出），其他一律回 `421` 並說明如何設定。國際化網域填 punycode（`xn--` 開頭）。設定值含 scheme、連接埠、路徑、萬用字元或空項目時服務拒絕啟動。

啟用 SSH 檔案傳輸時另請確認（詳見「[SSH 檔案傳輸](#ssh-檔案傳輸sftp)」）：上傳是分段的 `POST`，每塊 1 MiB（nginx 預設的 `client_max_body_size 1m` 剛好容得下）；下載是單一串流回應，大小可達單檔上限，代理不可緩衝整個回應或限制下載大小與時間。

服務本身限制同時連線數（全域 512、單一直連 IP 128，見「[安全邊界](#安全邊界)」），反向代理仍應在前端限制單一客戶端。`limit_conn_zone` 須放在 `http` 區塊，其餘放在對外的 `server` 區塊。每個開啟中的終端機或桌面（WebSocket）與每個進行中的下載、上傳區塊請求都各佔一條連線（HTTP/2 時每個並行請求都算一條）；一個瀏覽器開滿 32 個 tunnel 再加一般請求與檔案傳輸約 38 條，下例的 64 留有餘裕。多人經同一個 NAT 存取時請調高。

```nginx
# http 區塊
limit_conn_zone $binary_remote_addr zone=cracamole_conn:10m;

# server 區塊
client_header_timeout 10s;
limit_conn cracamole_conn 64;

location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header Origin $http_origin;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_buffering off;
    proxy_read_timeout 3600s;
    proxy_send_timeout 3600s;
}
```

服務會關閉閒置超過 10 秒的 keep-alive 連線。若代理另行設定了到本服務的連線重用（例如 Nginx `upstream` 的 `keepalive`），請讓代理先於服務關閉閒置連線（Nginx 在 `upstream` 區塊加 `keepalive_timeout 5s;`），避免偶發的 `502`。

### 環境變數

| 變數 | 必填 | 預設 | 說明 |
|---|---|---|---|
| `CRACAMOLE_ADMIN_PASSWORD` | **是** | — | 管理員密碼，12–256 bytes |
| `CRACAMOLE_ADMIN_USERNAME` | 否 | `admin` | 管理員帳號（1–128 bytes） |
| `CRACAMOLE_HTTP_BIND` | 否 | `127.0.0.1:8080`（容器內 `0.0.0.0:8080`） | 綁定位址 |
| `CRACAMOLE_DATA_DIR` | 否 | `data`（容器內 `/data`） | 資料目錄（自動設為 `0700`） |
| `CRACAMOLE_SECURE_COOKIE` | 否 | `false` | Cookie 加 `Secure`（HTTPS 時啟用） |
| `CRACAMOLE_TRUSTED_PROXIES` | 否 | 空 | 受信任代理 IP（逗號分隔） |
| `CRACAMOLE_ALLOWED_HOSTS` | 以網域開啟時 | 空 | `localhost` 與 IP 位址之外，另外接受的主機名稱（逗號分隔），見「[Host 檢查](#host-檢查)」 |
| `CRACAMOLE_FONT_DIRS` | 否 | 系統字型路徑 | 額外 CJK 後備字型目錄 |
| `CRACAMOLE_WEBRTC` | 否 | `0`（停用） | WebRTC 媒體路徑開關；`1` 啟用。停用時瀏覽器不嘗試 H.264，直接走古典 JPEG/PNG 顯示路徑（server 端同時忽略 `?webrtc=1`，舊客戶端不會黑屏） |
| `CRACAMOLE_TURN_URL` | 否 | 空 | TURN 中繼 URL，逗號分隔多個（例如 `turn:turn.example.com:3478?transport=udp`、`turns:turn.example.com:5349`）；每項必須以 `turn:`／`turns:` 開頭。設定後須一併提供帳號與密碼，否則啟動失敗 |
| `CRACAMOLE_TURN_USER` | 否 | 空 | TURN 帳號（設定 `CRACAMOLE_TURN_URL` 時必填） |
| `CRACAMOLE_TURN_CRED` | 否 | 空 | TURN 密碼（設定 `CRACAMOLE_TURN_URL` 時必填；只進 webrtc-rs ICE 設定，不寫入日誌、URL 或 Git） |
| `CRACAMOLE_MAX_FILE_BYTES` | 否 | `2147483648`（2 GiB） | SSH 檔案傳輸的單檔上限（bytes，上傳與下載皆適用）。空字串視為未設定；0、負數或帶單位字尾時服務拒絕啟動 |
| `LOG_LEVEL` | 否 | `info` | `error`／`warning`／`info`／`debug`／`trace`。空字串視為未設定；其他值服務拒絕啟動。見「除錯與日誌」 |

WebRTC 媒體路徑（RDP／VNC 的 H.264）預設停用，設 `CRACAMOLE_WEBRTC=1` 啟用；啟用後 ICE host candidate 是伺服器位址；經只轉送 TCP/HTTPS 的 reverse proxy（NPM）從網際網路連線時，瀏覽器到不了該 candidate，需要 `CRACAMOLE_TURN_*` 設定的 TURN 中繼才能穿透。另一項限制：頁面須為 secure context——Chrome 對純 `http://`（非 localhost）頁面會把 host candidate 混淆成 mDNS `*.local` 名稱，webrtc-rs 無法解析 `.local`，ICE 會飢餓并燒完 8 秒預算後回退古典路徑；WebRTC 要生效，UI 須以 HTTPS（或 localhost）提供，過渡期可用瀏覽器旗標 `--disable-features=WebRtcHideLocalIpsWithMdns`（LAN 實測：旗標下立即出畫面）。內附的 `coturn` 服務預設不啟動；要使用時在 `.env` 設定 `COMPOSE_PROFILES=turn` 與上述 `CRACAMOLE_TURN_*`，帳密未設定時它會拒絕啟動。TURN 帳密有值而 URL 為空時只會記警告（TURN 停用）；URL 有值而帳密不全、或 URL 缺少 `turn:`／`turns:` scheme 時啟動失敗並指出變數名稱。

## Windows 桌面版

`desktop-gpui/` 是以 GPUI 實作的 Windows 原生介面（預設），含群組、搜尋與快速連線、匯入／匯出、SSH／RDP 信任管理與四協定工作階段。它是獨立的 Cargo workspace，重用 `cracamole-store` 與 `cracamole-desktop` 的連線庫與驅動。Win32 版（`cracamole-desktop-win32`）保留為備援。

```powershell
.\scripts\run_desktop.ps1            # 預設 GPUI 版（隱藏輸入密碼）
.\scripts\run_desktop.ps1 -Release
.\scripts\run_desktop.ps1 -Legacy    # Win32 備援版
```

- 環境變數：`CRACAMOLE_ADMIN_USERNAME`／`CRACAMOLE_ADMIN_PASSWORD`（≥12 字元）、`CRACAMOLE_DESKTOP_DATA_DIR`、`CRACAMOLE_DESKTOP_SESSION_MAX_SECS`（1–28800，預設 8 小時，無效值會報錯退出）。
- 桌面資料存於 `%LOCALAPPDATA%\cracamole-desktop`，**不可與 Web 的 `CRACAMOLE_DATA_DIR` 設為同一目錄**，也不會自動遷移 Web 連線。
- 測試：`cd desktop-gpui; cargo test`（設 `RUST_MIN_STACK=536870912`）。
- **遠端輸入**：支援按鍵按住／放開、Shift／Ctrl／Alt 組合、F1–F12、Insert、滾輪、Ctrl+Alt+Del 按鈕與輸入法組字文字。Win 鍵不轉送，Alt+F4 保留給本機視窗。
- **相較 Win32 版仍缺**：「上一個連線／最近連線」快速切換；左右修飾鍵不區分。
- **驗收狀態**：自動化測試涵蓋本機 Telnet／SSH／RDP fixture 與最小 RFB 伺服器；實機可見畫面、實體輸入、輸入法、高 DPI 與真實 Windows／xrdp 服務**尚待驗收**。
- 設計準則詳見 [`web/GUIDELINES.md`](web/GUIDELINES.md) §5.1、§11、§12。

## 畫面停滯的復原與診斷

瀏覽器可經既有的 tunnel 送出兩個 cracamole 自有指令（非 Guacamole 標準）：

- `refresh`（無參數）：把目前已解碼的整個畫面重送一次，唯讀連線也可使用；不向遠端主機要求任何資料。
- `diag,<kind>,<hidden 0|1>,<a>,<b>`：瀏覽器端顯示狀態，僅由 `cracamole-web` 寫入伺服器紀錄，不轉給工作階段。`kind` 為 `decode-failed`／`decode-timeout`（a＝累計次數、b＝圖片位元組數）、`draw-failed`（a＝累計次數）、`stalled`／`recovered`（a＝毫秒、b＝未完成解碼數）、`hidden`／`visible`／`frozen`／`resumed`（a＝距上次變化毫秒）。每條連線每分鐘最多記 30 筆，其餘只計數；格式不符者忽略。

瀏覽器超過 10 秒未回應畫格時，伺服器記一次 `client did not acknowledge frames for …`，持續停滯時每 5 分鐘再記一次，收到回應並追上進度後記一次恢復與停滯總時間。協定外掛暫時不收輸入時，伺服器仍會讀取 `sync` 與 `disconnect`；暫存的輸入有上限，只合併連續的滑鼠移動。

## SSH 主機系統資訊

選用功能，僅支援 Linux SSH 主機，**預設關閉**。在連線編輯的「SSH 連線選項」勾選「顯示主機資訊（僅 Linux）」（參數 `enable-system-info=true`），連線後從「更多」選單的「主機資訊」開啟面板；面板開啟時，伺服器會在同一條 SSH 連線上另開一個 exec 通道取樣，關閉面板即關閉通道。Windows 桌面版不提供此功能。

- 內容：主機名稱、作業系統、核心版本與架構、開機時間、負載、CPU 使用率與數量、記憶體、swap、網路速率（排除 `lo`，最多 16 個介面）與本機檔案系統用量（最多 20 筆）。檔案系統一律先列 `/`，其他項目排除虛擬來源（`tmpfs`、`devtmpfs`、`udev`、`none`、`rootfs`、`shm`、`overlay`、`/dev/loop*` 等），同一來源裝置重複掛載（bind mount、容器）只列第一筆；ZFS 各資料集來源不同，分別列出。CPU 使用率與網路速率需要兩次取樣，第一次顯示為無資料。
- 節奏：開啟後立即取樣，約 1 秒後第二次，之後每 5 秒。
- 遠端指令是一行 `exec sh -c '…'`，只讀 `/proc`、`os-release` 並執行 `uname`、`cat`、`grep`、`df`；不寫暫存檔、不使用 `ps`、不讀任何命令列。`df` 只列本機檔案系統（`df -l`；BusyBox 依 `/proc/mounts` 的本機類型篩選），可用時加上 3 秒 `timeout`。若 `df` 仍然卡住，10 秒後先送出其他欄位（檔案系統為無資料），改開新通道並略過 `df`；已卡住的遠端 `df` 行程要等它自行返回才結束。
- 失敗時面板顯示原因（不支援／被拒絕／逾時／失敗），不自動重試；關閉再開啟面板才重試。開通道、exec 回覆與每次取樣各有 10 秒逾時，單次輸出上限 256 KiB。失敗不影響終端機。

啟用前請注意：

- **強制指令金鑰**：`authorized_keys` 的 `command="…"`（或 `ForceCommand`）會對第二個通道**再執行一次**。若該指令有副作用（啟動備份、發送通知等），不要啟用此功能。
- **MaxSessions**：第二個通道佔用一個 session。`sshd_config` 的 `MaxSessions 1` 或類似限制會使面板顯示「被拒絕」。
- **稽核紀錄**：遠端的 SSH 紀錄、auditd 與指令稽核會看到額外的 exec 通道與週期性執行的指令；`df` 卡住時或重新開啟面板時會再出現一次 exec。
- 採集內容不寫入本系統日誌，但遠端資料不可信：主機可以回報任意數值。

## SSH 檔案傳輸（SFTP）

SSH 連線可在瀏覽器上傳與下載檔案，**預設關閉**。走同一條已驗證的 SSH 連線另開 SFTP 通道，遠端須提供 `sftp` 子系統。檔案內容以 HTTP 傳送，不經 Guacamole 指令通道。Windows 桌面版與 Telnet／RDP／VNC 沒有此功能。

在連線編輯的「SSH 檔案傳輸」設定下列參數（名稱沿用 C 版 guacd），連線後從「更多」選單的「檔案」開啟面板。可瀏覽目錄、下載檔案、以選擇或拖放方式上傳（不支援資料夾）。

| 參數 | 預設 | 說明 |
|---|---|---|
| `enable-sftp` | 關 | 啟用檔案傳輸；未啟用的連線沒有入口，API 回 503 |
| `sftp-root-directory` | 帳號的起始目錄 | **只是面板開啟時的起始目錄**，不是隔離範圍；須為遠端絕對路徑 |
| `sftp-disable-upload` | 關 | 禁止上傳；`read-only=true` 的連線同樣禁止上傳 |
| `sftp-disable-download` | 關 | 禁止下載 |

**權限以 SSH 帳號為準。** 能讀寫哪些檔案完全由遠端帳號決定；需要限制範圍時請在 SSH 伺服器端設定（專用帳號、`ChrootDirectory` 等）。開放前請確認符合企業政策：瀏覽器檔案傳輸可能繞過既有的檔案交換管控；若組織以 WAF、DLP 或代理伺服器檢查進出檔案，請確認本服務的路徑在其涵蓋範圍內，不要為了讓傳輸通過而自行停用檢查。

傳輸方式：

- 上傳分段進行，每塊 1 MiB，全部使用 `POST`。代理回 413 或非本服務格式的 403 時自動減半重送（最小 64 KiB），仍被擋就停止並提示。網路中斷、502、504 時查詢伺服器已收到的位置後續傳，每塊最多重試 3 次。上傳閒置 60 秒即中止並清除。
- 上傳先寫入目標目錄的 `.cracamole-*.part`，完成後才改名為目標檔名。同名檔案會先詢問是否覆寫；同名資料夾無法覆寫。
- 下載以一次性 ticket（60 秒有效，仍須登入）開啟單一串流，由瀏覽器直接存檔；中途失敗時瀏覽器顯示下載失敗。

限制：

- 每個工作階段同時 4 個傳輸（上傳＋下載）；面板一次最多同時上傳 2 個，其餘排隊。全系統另限 16 個未完成的上傳。
- 目錄清單最多 10,000 筆（名稱總長另限 4 MiB），超過時標示已截斷。
- **切換連線或返回連線庫時，上傳在背景繼續**（含排隊中的檔案），直到完成或該連線的工作階段結束；切回時面板保留原目錄、進度與結果。背景的完成、失敗與同名待確認以提示告知，連線庫的主機顯示「上傳中 N」「待確認 N」「上傳失敗 N」。同名檔案不會自動覆寫，也不擋住其他檔案。
- 工作階段一結束，上傳即取消且**不會續傳**：中斷、重新連線（含分頁暫停後的自動重連）、斷線、超過保持上限被淘汰、刪除連線、重新整理或關閉頁面、登出、登入到期。超過上限的淘汰、調低保持數量、「切換即中斷」模式的切換與返回連線庫，會先列出未完成數量請你確認；重新整理與關閉頁面由瀏覽器提示；按「中斷」不另外確認。瀏覽器正在進行的下載在切換後仍繼續（連線保持時），但中斷該工作階段、登出或服務關機會使下載失敗。
- **分頁在背景時**瀏覽器可能放慢計時器：上傳由網路回應推進，通常不受影響，但失敗重試的等待可能被拉長，超過伺服器 60 秒閒置上限時該上傳會失敗。瀏覽器凍結分頁或電腦睡眠時 tunnel 會中斷，上傳隨之取消；自動重連只重開畫面上的連線，不會續傳。長時間背景節流下的行為尚未實測。
- 覆寫保留原檔的權限位元，但**不保留擁有者、群組、ACL 與延伸屬性**（實際上是以新檔取代）。目標是符號連結時取代其指向的檔案。
- 遠端不支援 `posix-rename@openssh.com` 時，覆寫會先把原檔改名再放上新檔，期間目標短暫不存在；途中失敗可能留下 `.cracamole-*.bak`。
- SSH 連線中斷或服務行程被強制結束時，遠端可能殘留 `.cracamole-*.part`（或 `.bak`），需自行刪除。
- 非 UTF-8 檔名會顯示但無法操作。
- 目前沒有更名、刪除與新增資料夾；RDP／VNC 檔案交換尚未支援。

## 除錯與日誌

### 在哪裡看

- **網頁「系統日誌」**：記憶體中最近 1,000 筆，服務重啟即清空。可用訊息、模組或識別（`conn=…`、`sid=…`、`transfer=…`）搜尋；「複製全部」包含時間、等級、模組與識別。
- **容器輸出**：`docker compose -p cracamole logs -f cracamole`。`docker/compose.yml` 使用 `json-file` 輪替，單檔 10 MB、最多 5 份，超過即刪除最舊者；容器重建時一併清除。需要長期保存請另行收集。
- 本機執行時寫到 stderr。

### 開啟 debug

在 `.env` 設定 `LOG_LEVEL=debug`（或 `trace`）後重新建立服務（`docker compose … up -d`）。`debug`／`trace` **只套用本專案的模組**；第三方套件固定只記 `warning` 以上（`LOG_LEVEL=error` 時只記 `error`），且不提供開啟方式，因為它們的除錯輸出可能帶出連線機密。因此 `info` 等級下不再出現第三方套件的 `info` 訊息。查完問題請改回 `info`。

### 一行的格式

```
2026-12-25T06:07:04.920Z INFO    cracamole_web::files [conn=ae7a78c1-d612-452f-aacd-60976dafbb8d sid=60838dbd transfer=2] upload completed: bytes=12582917 duration_ms=6571 average_kib_s=1870
```

| 欄位 | 說明 |
|---|---|
| 時間 | UTC，毫秒 |
| 等級 | `ERROR`、`WARNING`、`INFO`、`DEBUG`、`TRACE` |
| 模組 | 寫出這行的程式模組（tracing target） |
| `conn=` | 連線庫中已保存的連線 id |
| `sid=` | 這一次工作階段的 8 字短碼（不是授權憑證）；重新連線會換新的 |
| `transfer=` | 一次檔案傳輸的流水編號，與 upload id、ticket 無關 |
| `[-]` | 不屬於任何連線（啟動、登入等） |
| 訊息 | 換行與控制字元一律跳脫（例如 `\n`），一筆紀錄只佔一行 |

獨立的 `guacd` 執行檔維持 C 版格式（`guacd[pid]: LEVEL:\t訊息`），沒有時間與識別欄位。

### 追一條連線

先找 `web tunnel opened:` 那一行取得 `conn=` 與 `sid=`，再用 `sid=` 過濾：網頁服務、工作階段層、協定外掛（SSH／Telnet／RDP／VNC）與 SFTP 的紀錄都帶同一組識別。結束原因在 `web tunnel closed: … reason=`（`browser-disconnect`、`browser-closed`、`session-ended`、`logout`、`login-expired`、`shutdown`）。

```sh
docker compose -p cracamole logs cracamole | grep 'sid=60838dbd'
```

### 檔案傳輸

- `upload started`／`completed`（大小、耗時、平均速度）、`download started`／`completed`。
- `… aborted: reason=`：`user-cancelled`、`client-cancelled`（瀏覽器中斷下載）、`browser-gave-up`（上傳失敗後頁面的清理）、`session-ended`、`logout`、`login-expired`、`idle`、`shutdown`。
- `… failed: step=… error=… sftp=…`（`WARNING`）：停在哪一步（例如 `open-channel`、`subsystem`、`init`、`stat`、`open`、`read`、`write`、`rename`、`forward`）、錯誤類別與 SFTP 狀態碼名稱。
- `… rejected:`（`INFO`）：同名、權限不足、找不到等可預期的結果。

**被公司代理或 WAF 擋下時**，請求到不了本服務，只能靠瀏覽器回報。`source=other` 表示回應不是本服務產生的，`source=service` 是本服務回的，`source=none`（`status=0`）是網路中斷或逾時：

```
… INFO    cracamole_web::files [conn=… sid=6b1d6a1b transfer=8] upload started: bytes=3145728 overwrite=false
… INFO    cracamole_web::diag [conn=… sid=6b1d6a1b] browser upload report: upload-shrunk stage=chunk status=413 source=other transfer=8 chunk_bytes=1048576 next_chunk_bytes=524288
…（每次減半一行，直到 64 KiB）
… WARNING cracamole_web::diag [conn=… sid=6b1d6a1b] browser upload report: upload-failed stage=chunk status=413 source=other transfer=8 sent_bytes=0 file_bytes=3145728
… INFO    cracamole_web::files [conn=… sid=6b1d6a1b transfer=8] upload aborted: reason=browser-gave-up bytes=0/3145728 duration_ms=207
```

瀏覽器回報走該工作階段的 tunnel，只接受固定字詞與數字，每條連線每分鐘最多記 30 筆。tunnel 本身已中斷時回報會遺失；下載被中間設備擋下時沒有瀏覽器回報。

### 刻意不記錄

密碼、私鑰、密語、cookie、下載 ticket、upload id、檔名、路徑、檔案內容、遠端回傳的錯誤訊息文字（可能含路徑），以及瀏覽器送來的任意文字。程式發生 panic 時，日誌只記位置（`panic at 檔案:行:欄`）；panic 訊息可能含資料，只由 Rust 預設行為寫到 stderr（可能多行、未跳脫），不進網頁日誌。分享日誌前仍請檢查：其中包含主機位址、帳號等連線資訊。

啟動時會記一行版本與生效設定（監聽位址、log 等級、WebRTC、單檔上限、是否設定受信任代理與額外主機名稱）；`LOG_LEVEL` 為 `warning`／`error` 時看不到這行。

## 安全邊界

1. **驗證與 Session**：密碼由環境變數提供、無預設值、至少 12 字元；Argon2id 雜湊（併發受限）；登入限流只計失敗：每個來源（IPv4 位址，或 IPv6 /64）60 秒內最多 10 次，超限 `429`，登入成功即清除；全部來源 60 秒內失敗超過 30 次後，每次驗證前加入漸進延遲（最多 2 秒，只延遲不拒絕）；來源表上限 1024 筆，滿了淘汰最舊者；`Host` 只接受 `localhost`、IP 位址與設定的名稱（`421`）；Cookie 為 `HttpOnly; SameSite=Strict`、8 小時、存於記憶體；狀態變更 API 與 WebSocket 升級強制同源檢查；登出、到期或收到 `SIGTERM`／`SIGINT` 時立即中止該 Session 的所有 tunnel 與探測。
   - **連線逾時與上限**（固定值，不可設定）：服務只使用 HTTP/1。請求標頭須在 10 秒內送完（閒置 keep-alive 亦為 10 秒）；登入與 WebRTC signaling 的請求內容須在 10 秒內送完，逾時回 `408`。同時連線（含 WebSocket）全域最多 512 條、單一直連 IP（IPv6 以 /64 計）最多 128 條，超過的新連線立即關閉並記警告（每分鐘最多一行）；`CRACAMOLE_TRUSTED_PROXIES` 列出的代理不受單一 IP 上限限制。未設定受信任代理、或經 NAT 存取時，所有使用者共用同一個 128 條額度。回應傳送（下載）沒有時限，刻意慢讀的客戶端只受連線上限約束。
2. **主機身分**：SSH 嚴格比對 `known_hosts`（含 `@revoked`），首次連線先阻擋並顯示 SHA-256 指紋供核對，**絕不靜默降級為不驗證**；RDP 預設驗證憑證鏈，自簽憑證可核對後釘選指紋。探測全系統最多 4 併發、10 秒逾時，且不傳送登入帳密。
3. **資源預算**：RDP 與 VNC 桌面單邊上限 4096px，全程序圖形記憶體分別為 512 MiB／256 MiB；VNC 有解壓縮上限，且設了帳密卻只提供「無驗證」時拒絕連線。剪貼簿每連線最多 4 條串流、256 KiB；SSH／Telnet 貼上會過濾 `ESC` 與危險控制字元。
4. **機密保存（重要）**：連線設定以原子替換寫入 `/data/connections.json`（目錄 `0700`、檔案 `0600`）。**密碼、私鑰、密語目前以明文保存，尚未實作靜態加密**，請保護 Docker volume、備份與 `.env`。HTTP API 只回傳 `configured_secrets` 清單，不回傳機密原文。
5. **VNC／ARD 只加密登入憑證，畫面與輸入不加密**，請在受信任網路、VPN 或 SSH 通道內使用。
6. **已知依賴公告**：`rsa` 的 RUSTSEC-2023-0071（RSA 私鑰運算時序側通道）暫時在 [`.cargo/audit.toml`](.cargo/audit.toml) 忽略：修正版需升級 IronRDP，而新版 IronRDP 會使對 xrdp 的 RDP 連線失敗。受影響的只有 SSH 以 RSA 私鑰登入；高敏感環境請改用 Ed25519／ECDSA 私鑰。理由與解除條件記於該檔。

## 測試與驗證

```sh
# Rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# SFTP 端對端（chromium → cracamole-web → SSH fixture → OpenSSH sftp-server，無須 Docker；
# 需 tests/e2e 已 npm ci 並安裝 chromium，預設忽略）。gib_ 案例另實傳 1 GiB，需約 4 GiB 暫存空間
cargo test -p cracamole-web --test browser_files --locked -- --ignored --nocapture

# 前端單元測試（tests/e2e/*.test.js 全部；需 Node.js 22 以上，無須 npm ci 或 Docker，CI 執行同一指令）
npm --prefix tests/e2e run test:unit

# 完整瀏覽器 E2E（SSH / Telnet / RDP 測試容器 + Playwright）
docker compose -p cracamole-e2e -f docker/compose.e2e.yml up -d --build --wait
cd tests/e2e && npm ci && npx playwright install chromium && npm test
docker compose -p cracamole-e2e -f docker/compose.e2e.yml down -v
```

- 使用遠端 Docker 主機：`scripts/e2e_remote.sh user@docker-host`；RDP 快速迴圈 `scripts/rdp_dev.sh`；VNC 互通 `scripts/vnc_dev.sh`；文字編碼 `scripts/text_dev.sh`。
- 部分整合測試需要 `ssh-keygen`、`sh` 或 CJK 字型，缺少時會自動跳過；檢視結果請區分「通過」與「略過」。
- 相容性：`web/vendor/` 為唯讀的上游 `guacamole-common-js`（`python scripts/vendor_guacamole.py` 重建）；C 版 guacd 參數差分測試見 `tests/oracle/`；模糊測試見 [`fuzz/`](fuzz/README.md)。
- **VNC**：ARD 驗證以獨立實作向量與模擬伺服器交叉核對，**尚未在真實 macOS 驗證**；VNC 密碼、ZRLE 與縮放已對真實 TigerVNC 驗證；Tight 編碼（Fill／Basic（含 Palette／Gradient 過濾器）／JPEG）依 Tight 規格 §1.7.6.7 實作並經 mock 伺服器完整管線單元測試，**實機互通尚未驗證**。連 Mac 需開啟「系統設定 > 一般 > 共享 > 螢幕共享」，中文剪貼簿請將「剪貼簿文字編碼」設為 UTF-8。
- **文字編碼**：SSH／Telnet 預設 UTF-8，舊系統可手動選 Big5、GBK、Shift_JIS 等，不自動猜測；RDP 使用 Unicode，不受此設定影響。複雜文字塑形、雙向文字與實機 IME 尚未完整驗收。

## 範圍與路線

| 類別 | 已實作 | 尚未納入 |
|---|---|---|
| 協定 | SSH、Telnet、RDP（NLA/TLS、動態縮放）、VNC（ARD、Tight/ZRLE/Hextile/CopyRect/Raw） | VNC 遠端游標／客戶端縮放、Kubernetes、Serial、RDP 音訊／磁碟機／RemoteApp |
| 檔案 | SSH（SFTP）瀏覽、上傳、下載 | RDP／VNC 檔案交換、更名、刪除、新增資料夾 |
| 管理 | 單一管理員、限流、同源檢查、受信任代理 | 多使用者、RBAC、OIDC／LDAP、靜態加密 |
| 介面 | 亮暗主題、最大化畫面、覆蓋式連線庫、群組與常駐狀態、行動端輔助鍵、多連線並存（切換主機或返回連線庫時保持最多 3／5／8 條，預設 3 條，可改為切換即中斷） | 分頁列式切換、錄影回放、共享連線 |

## 致敬與授權

`cracamole` 深受 **Apache Guacamole™** 啟發，並於 `web/vendor/` 沿用其 `guacamole-common-js`（Apache-2.0，保留 [`LICENSE`](web/vendor/LICENSE) 與 [`NOTICE`](web/vendor/NOTICE)）。本專案並非要取代大型多租戶部署，而是提供零 Java、零外部資料庫的輕量單一執行檔方案。

- 本專案程式碼採用 [Apache License 2.0](LICENSE)；第三方組件（`guacamole-common-js`、`crates/guac-terminal/assets/fonts/` 的 DejaVu 字型）依其原授權保留。
- Apache Guacamole 與 Apache 標誌為 Apache Software Foundation 的商標，本專案與其無隸屬或官方背書關係。
- 如發現版權或授權疑慮，請透過 GitHub Issues 聯繫，將盡快核實處理。
