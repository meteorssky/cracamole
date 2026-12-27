# 專案工作準則

本檔適用整個 repository；文件與工作回覆使用繁體中文。先讀本檔及 `README.md`，再依任務讀實際程式碼。使用者最新的明確需求優先於舊計畫；不得以舊 C 系統的設計推翻產品範圍。

## 現行產品範圍

- 整套系統不使用 Java。伺服器為 Rust，瀏覽器使用 HTML／CSS／JavaScript；不得恢復 Java webapp、Tomcat 或 Maven 作為建置、部署或 E2E 依賴。
- 第一版採單一管理員，提供登入／登出、連線新增／編輯／刪除、本機保存與瀏覽器 SSH／Telnet。使用者已要求加入 RDP（`proto-rdp`，IronRDP 引擎），開發中，範圍見 README；另已要求加入 VNC（`proto-vnc`，自製 RFB 客戶端，以 macOS 螢幕共享的 ARD 驗證為優先），範圍見 README；多使用者、角色、錄影與共享連線延後。使用者另已要求 SSH 檔案交換（SFTP：瀏覽、上傳、下載，預設關閉，僅 Web），限制見 README；RDP／VNC 檔案交換、更名、刪除、新增資料夾仍延後。使用者另已要求 SSH 主機系統資訊（僅 Linux、預設關閉、另開 exec 通道；第一階段不含程序清單、GPU 與走勢圖），限制與注意事項見 README。
- 完整系統入口為 `cracamole-web`，內嵌私人 loopback daemon；`web/` 靜態資產編入 binary。正式執行不需要 Node.js 或外部資料庫；Node.js 僅供瀏覽器測試工具使用。
- 正式部署使用 `docker/compose.yml`、`docker/cracamole-web.Dockerfile`。`guacd` 獨立映像與 C oracle 僅保留相容性用途，不代表完整 Web 系統。

## 架構與資料

- Workspace 共十三個 crate；維持依賴方向，底層不得依賴 Web 層，`guac-testkit` 僅作 dev-dependency。Windows 原生介面開發中，須共用 Rust 協定與連線設定核心；完成前不得宣稱已完成驗收。
- Windows 原生版的連線庫使用獨立私有目錄 `CRACAMOLE_DESKTOP_DATA_DIR`（預設 `%LOCALAPPDATA%\cracamole-desktop`）；不得與 Web 的資料目錄共用，因跨程序寫入尚未協調。既有資料不自動搬移，機密仍為明文。
- `tests/rdp-fixture/` 是僅綁定 loopback、具獨立 Cargo lockfile 的 Rust 測試伺服器，不是正式部署入口；不可為配合它而變更產品 IronRDP 版本或弱化憑證驗證。
- 管理員帳密由環境變數提供，沒有正式預設密碼。沿用 Argon2id、HttpOnly／SameSite cookie、同源檢查與登入限流；登出、session 到期與關機須關閉相關 tunnel。
- SSH 未知金鑰必須先核對指紋並保存信任，不得自動略過驗證；撤銷優先於允許，不支援的安全標記與無效 known_hosts 必須拒絕載入。主機身分探測有總時限與共用併發額度，並隨 session／關機取消。
- 代理來源只透過 `CRACAMOLE_TRUSTED_PROXIES` 明確列出的 peer IP 信任其覆寫的單一 `X-Real-IP`；不得直接信任任意轉送標頭。設定方式見 README。
- `/health` 以外的請求只接受 `Host` 為 `localhost`、IP 位址字面值或 `CRACAMOLE_ALLOWED_HOSTS` 列出的名稱（防 DNS rebinding）；Secure cookie 啟用時同源檢查只接受 `https`。登入限流只計失敗，且須在驗證前預扣。HTTP 連線由 `serve.rs` 服務（僅 HTTP/1），須保有標頭／請求內容時限與全域、單一來源連線上限，額度隨 socket（含 WebSocket）結束才歸還；新增「驗證前就讀取內容」的路由須掛 `limit_body_read`。
- RDP／VNC 解碼圖必須在配置前驗證遠端尺寸並取得共用記憶體額度；VNC 設定了帳密卻只收到「無驗證」時須拒絕連線，不得降級；剪貼簿須限制活動串流數、總 bytes 與閒置時間。終端機貼上不得讓文字內的 ESC／控制碼突破 bracketed paste 邊界。
- SFTP 檔案內容走 HTTP（分段 POST 上傳、一次性 ticket 下載），不走 Guacamole 指令通道；每個端點須登入，除下載 GET 外檢查同源。tunnel 結束必定移除其檔案登記並中止傳輸。記憶體用量不得隨檔案大小成長；日誌不得含檔案內容、遠端路徑、檔名、遠端錯誤訊息文字、ticket 或 upload id；以 `transfer=` 流水編號串起同一次傳輸。`sftp-root-directory` 只是起始目錄，不得宣稱為隔離。
- 連線設定保存於私有 JSON／Docker volume。機密目前未做靜態加密，Unix 目錄／檔案權限為 0700／0600；不得宣稱已加密。API 不回傳密碼、私鑰或密語；不得寫入 URL、日誌或 Git。目的地及安全設定不變時，編輯未提供的機密保留，明確空值清除；變更協定、主機、連接埠或安全設定時不得沿用未提供的機密。
- Windows 桌面版一次性 SSH 的獨立主機信任保存於私有資料目錄的 `ssh-identities.json`，只含目的地與公鑰；須驗證存取權限、原子寫入，並拒絕覆寫衝突的既有身分。
- daemon 僅監聽私人 loopback，不發布 4822。正式 Compose 預設僅發布主機 loopback HTTP；遠端使用透過 HTTPS reverse proxy，保留 Host 與 WebSocket，啟用 Secure cookie。
- 前端（`web/`）與 Windows 原生桌面介面（`crates/cracamole-desktop`）的 UI/UX 變更必須遵守 `web/GUIDELINES.md` 與 `design.md`（無建置步驟、CSP、token、無障礙、現代化極速連線與連線設定複製準則、§12 桌面版商業級雙欄工作台與自動化測試契約、測試與完成定義）；全平台診斷與設計背景見 `design.md` 與本機 `docs/ux-redesign.md`。
- `web/vendor/` 的 Apache JavaScript 保留 LICENSE／NOTICE；更新時使用釘選來源與 checksum。
- SSH／Telnet 預設 UTF-8，舊編碼只在遠端終端機文字邊界轉換；串流解碼須保留跨封包字元，無法表示的輸入必須在該次寫入前整批拒絕。不得將舊編碼套用到 SSH 驗證、Web API、Guacamole 或 RDP Unicode 剪貼簿，也不得自行正規化密碼。

## 驗證與回歸

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

在 Windows 上執行 cargo 一律沿用使用者的系統設定（`~/.cargo/config.toml` 的 `target-dir`／`build-dir`），不得以環境變數、`--target-dir` 或 `--config` 覆蓋；需要跑多組 cargo 指令時依序執行，不並行。

涉及 SFTP、檔案 API 或檔案面板的修改另跑 `cargo test -p cracamole-web --test browser_files --locked -- --ignored --exact browser_sftp_end_to_end`（需 chromium 與 OpenSSH `sftp-server`，缺少時會失敗並說明，不算通過）。

依改動範圍執行必要檢查，純文件修改不必重跑產品測試。Docker／瀏覽器流程見 README；E2E 只使用 Rust 應用與 sshd／telnetd fixture。涉及顯示、tunnel 或關機的修改須保留以下驗證：

- 驗證瀏覽器合成後的實際終端機截圖，不能只讀 canvas backing buffer；維持終端機 stacking context，避免負 z-index canvas 被背景遮蔽。
- tunnel 關閉須更新前端狀態；正常 WebSocket 關閉送 1000。關閉測試不可把任意錯誤／EOF 當作正常關閉。
- 活躍 SSH 的 SIGTERM／SIGINT 必須在時限內 exit 0，並讓頁面顯示連線結束。
- 保存終端機最小格點、尺寸／字型配置上限、共享字型快取、單一 CJK fallback 與 idle heartbeat 等現有防護，不可為了讓測試通過而移除。
- Docker 使用持久 Cargo target cache 時，必須確保來源更新會重新編譯，避免舊 mtime 導致映像帶入過期 binary。

測試通過數、ignored／缺少環境而跳過、實際執行的平台與尚未驗收項目須分別說明。已有 CI 設定不代表已執行；單一管理員第一版通過也不代表長時間 fuzz、arm64 及全部 MVP 硬化門檻完成。

## 參考來源與環境

- `reference/guacamole-server/` 唯讀、不屬於本 repo；不可修改、commit 或直接複製 C 程式碼進 Rust crate。C 筆記僅作相容性事實參考，與實測不符時更正；安全缺陷不照抄。
- 現行規格與證據見本機 `docs/java-free-mvp.md`、`docs/java-free-validation-report.md`、`docs/MVP-STATUS.md`。`docs/`、`reference/` 依既有設定被忽略，不得自行變更追蹤偏好；重要啟動規則亦須保留在可追蹤的 README／本檔。
- 遠端驗證先檢查現有程序、容器與資源；測試設記憶體／PID 上限。完成後保存證據，只清理本輪建立的容器、網路、volume 與 forwarding，不影響其他服務。
- 變更範圍或部署入口時，同步更新 README、本檔、CLAUDE.md 及適用計畫；不要留下互相矛盾的準則。
