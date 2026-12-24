//! 共用連線設定驗證與保存。
#![forbid(unsafe_code)]

pub mod credentials;
pub mod keys;
pub mod portable;

use keys::KEY_ID;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroizing;

const SECRETS: &[&str] = &["password", "private-key", "passphrase"];

#[derive(Clone, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub params: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
pub struct Draft {
    pub name: String,
    pub protocol: String,
    pub params: BTreeMap<String, String>,
}

#[derive(Serialize)]
pub struct PublicConnection {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub params: BTreeMap<String, String>,
    pub configured_secrets: Vec<String>,
}

impl Connection {
    pub fn public(&self) -> PublicConnection {
        PublicConnection {
            id: self.id.clone(),
            name: self.name.clone(),
            protocol: self.protocol.clone(),
            params: self
                .params
                .iter()
                .filter(|(key, _)| !SECRETS.contains(&key.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            configured_secrets: SECRETS
                .iter()
                .filter(|key| self.params.get(**key).is_some_and(|s| !s.is_empty()))
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

/// Numeric advanced settings: (parameter, minimum, maximum, message shown next to the field).
const NUMERIC_OPTIONS: &[(&str, u32, u32, &str)] = &[
    (
        "timeout",
        1,
        120,
        "連線逾時須為 1 到 120 的整數，或留空使用預設值。",
    ),
    (
        "scrollback",
        1,
        100_000,
        "捲動緩衝須為 1 到 100000 的整數，或留空使用預設值。",
    ),
    (
        "server-alive-interval",
        0,
        3600,
        "保持連線間隔須為 0 到 3600 的整數，或留空。",
    ),
    (
        "font-size",
        6,
        72,
        "字型大小須為 6 到 72 的整數，或留空使用預設值。",
    ),
];

/// A rejected draft: which form field is wrong and what the user should do.
#[derive(Debug, PartialEq, Eq)]
pub struct Invalid {
    pub field: &'static str,
    pub message: &'static str,
}

fn invalid(field: &'static str, message: &'static str) -> Invalid {
    Invalid { field, message }
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for Invalid {}

/// `Store::save` 的拒絕原因；呼叫端可由 `get_ref` downcast 取回 [`Invalid`]。
fn rejected(error: Invalid) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error)
}

/// `key-id` 僅限 SSH，且與其他驗證方式（密碼、私鑰、密語）只能擇一：
/// 只要這些參數出現就拒絕，即使值為空字串。
fn check_key_reference(draft: &Draft) -> Result<(), Invalid> {
    let Some(id) = draft.params.get(KEY_ID) else {
        return Ok(());
    };
    if draft.protocol != "ssh" {
        return Err(invalid(KEY_ID, "只有 SSH 連線可以使用金鑰庫。"));
    }
    if SECRETS.iter().any(|key| draft.params.contains_key(*key)) {
        return Err(invalid(
            KEY_ID,
            "使用金鑰庫時不可同時填寫密碼、私鑰或密語，驗證方式只能擇一。",
        ));
    }
    if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.hyphenated().to_string() == *id) {
        return Err(invalid(KEY_ID, "金鑰代號無效，請重新選擇金鑰。"));
    }
    Ok(())
}

fn create_private_dir(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(directory)
}

/// 讀取私有 JSON 檔；不存在回傳 `None`。解析失敗只回傳固定訊息，
/// 因為 serde 的錯誤可能引述檔案內的機密。
fn read_private_json<T: DeserializeOwned>(
    path: &Path,
    corrupt: &'static str,
) -> io::Result<Option<T>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, corrupt))
}

/// 以同目錄暫存檔（Unix 為 0600）寫入、同步後原子替換。
async fn write_atomic(path: PathBuf, bytes: Zeroizing<Vec<u8>>) -> io::Result<()> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(())
    })
    .await
    .map_err(io::Error::other)?
}

pub fn validate(draft: &Draft) -> Result<(), Invalid> {
    if draft.name.trim().is_empty() || draft.name.chars().count() > 120 {
        return Err(invalid("name", "請輸入 1 到 120 個字元的連線名稱。"));
    }
    static REGISTRY: std::sync::OnceLock<guacd::Registry> = std::sync::OnceLock::new();
    let Some(plugin) = REGISTRY
        .get_or_init(guacd::Registry::builtin)
        .get(&draft.protocol)
    else {
        return Err(invalid(
            "protocol",
            "不支援這個協定，請改選 SSH、Telnet、RDP 或 VNC。",
        ));
    };
    check_key_reference(draft)?;
    if draft.params.len() > 64
        || draft.params.iter().any(|(key, value)| {
            !(key == KEY_ID || plugin.arg_names().contains(&key.as_str()))
                || value.chars().count() > guac_protocol::MAX_ELEMENT_LEN
                || value.contains('\0')
        })
    {
        return Err(invalid(
            "params",
            "有欄位的內容無效或過長，請檢查後重新儲存。",
        ));
    }
    if draft
        .params
        .get("hostname")
        .is_none_or(|s| s.trim().is_empty() || s.len() > 255)
    {
        return Err(invalid(
            "hostname",
            "請填寫主機名稱或 IP（最長 255 字元）。",
        ));
    }
    for (name, min, max, message) in NUMERIC_OPTIONS {
        if let Some(text) = draft
            .params
            .get(*name)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
        {
            if !text
                .parse::<u32>()
                .is_ok_and(|n| (*min..=*max).contains(&n))
            {
                return Err(invalid(name, message));
            }
        }
    }
    if let Some(label) = draft.params.get("character-encoding") {
        if guacd::TextEncoding::parse(Some(label)).is_err() {
            return Err(invalid(
                "character-encoding",
                "不支援這個文字編碼，請選擇 UTF-8 或清單中的舊編碼。",
            ));
        }
    }
    if let Some(pin) = draft
        .params
        .get("server-cert-sha256")
        .filter(|s| !s.trim().is_empty())
    {
        if guacd::normalize_fingerprint(pin).is_none() {
            return Err(invalid(
                "server-cert-sha256",
                "憑證指紋須為 64 個十六進位字元（SHA-256），可含冒號或空白；或留空。",
            ));
        }
    }
    if draft.protocol == "rdp"
        && draft.params.get("ignore-cert").is_some_and(|v| v == "true")
        && draft
            .params
            .get("server-cert-sha256")
            .is_none_or(|s| s.trim().is_empty())
        && !matches!(
            draft.params.get("security").map(String::as_str),
            None | Some("") | Some("nla")
        )
    {
        return Err(invalid(
            "ignore-cert",
            "不驗證憑證時必須選「僅 NLA」，或改為填入憑證指紋。",
        ));
    }
    if let Some(port) = draft.params.get("port").filter(|s| !s.is_empty()) {
        if port.parse::<u16>().ok().filter(|p| *p > 0).is_none() {
            return Err(invalid(
                "port",
                "連接埠須為 1 到 65535 的數字，或留空使用預設值。",
            ));
        }
    }
    Ok(())
}

/// Parameters that decide where, and under what verification, saved secrets are sent.
/// Pins (`host-key`, `server-cert-sha256`) are deliberately excluded: trusting a host
/// updates them on an otherwise unchanged connection.
const DESTINATION: &[&str] = &["hostname", "port", "ignore-cert", "security"];

/// Saved secrets may only be carried over when the destination is unchanged;
/// otherwise a stolen session could redirect them to an attacker's host.
fn same_destination(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> bool {
    let norm = |params: &BTreeMap<String, String>, key: &str| {
        params
            .get(key)
            .map(|v| v.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };
    DESTINATION
        .iter()
        .all(|key| norm(old, key) == norm(new, key))
}

pub struct Store {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, Connection>>,
}

impl Store {
    /// 讀取單筆既有連線供本機協定引擎使用；不存在時不建立檔案。
    pub async fn get_existing(directory: PathBuf, id: String) -> io::Result<Option<Connection>> {
        tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(directory.join("connections.json"))?;
            let mut entries: BTreeMap<String, Connection> =
                serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            Ok(entries.remove(&id))
        })
        .await
        .map_err(io::Error::other)?
    }
    /// 載入既有連線的公開欄位；不建立資料目錄，亦不回傳機密。
    pub async fn list_existing(directory: PathBuf) -> io::Result<Vec<PublicConnection>> {
        tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(directory.join("connections.json"))?;
            let entries: BTreeMap<String, Connection> =
                serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            Ok(entries.values().map(Connection::public).collect())
        })
        .await
        .map_err(io::Error::other)?
    }

    pub async fn open(directory: PathBuf) -> io::Result<Self> {
        let path = directory.join("connections.json");
        let entries = tokio::task::spawn_blocking({
            let path = path.clone();
            move || -> io::Result<BTreeMap<String, Connection>> {
                create_private_dir(path.parent().unwrap())?;
                Ok(
                    read_private_json(&path, "connections.json 格式無效，未做任何變更。")?
                        .unwrap_or_default(),
                )
            }
        })
        .await
        .map_err(io::Error::other)??;
        Ok(Self {
            path,
            entries: Mutex::new(entries),
        })
    }

    pub async fn list(&self) -> Vec<PublicConnection> {
        self.entries
            .lock()
            .await
            .values()
            .map(Connection::public)
            .collect()
    }
    pub async fn get(&self, id: &str) -> Option<Connection> {
        self.entries.lock().await.get(id).cloned()
    }

    /// 新增或更新連線。`key-id` 規則不符或引用的金鑰不存在時回傳
    /// `InvalidInput`，內含 [`Invalid`]。
    pub async fn save(
        &self,
        id: Option<&str>,
        draft: Draft,
    ) -> io::Result<Option<PublicConnection>> {
        check_key_reference(&draft).map_err(rejected)?;
        let reference = draft.params.get(KEY_ID).cloned();
        // 持有到寫入完成，期間該金鑰不能被刪除。
        let _references = match reference {
            Some(_) => Some(keys::REFERENCES.lock().await),
            None => None,
        };
        let mut entries = self.entries.lock().await;
        let mut next = entries.clone();
        let id = match id {
            Some(id) if next.contains_key(id) => id.to_string(),
            Some(_) => return Ok(None),
            None => Uuid::new_v4().to_string(),
        };
        let uses_vault = reference.is_some();
        if let Some(key) = reference {
            let directory = self.path.parent().unwrap().to_path_buf();
            if !keys::exists(directory, key).await? {
                return Err(rejected(invalid(
                    KEY_ID,
                    "選擇的金鑰已不存在，請重新選擇。",
                )));
            }
        }
        let mut params = draft.params;
        if let Some(old) = next.get(&id) {
            // 改用金鑰庫時捨棄已存的內嵌機密，兩者不可並存。
            if !uses_vault
                && old.protocol == draft.protocol
                && same_destination(&old.params, &params)
            {
                for key in SECRETS {
                    if !params.contains_key(*key) {
                        if let Some(value) = old.params.get(*key) {
                            params.insert(key.to_string(), value.clone());
                        }
                    }
                }
            }
        }
        let connection = Connection {
            id: id.clone(),
            name: draft.name.trim().to_string(),
            protocol: draft.protocol,
            params,
        };
        let public = connection.public();
        next.insert(id, connection);
        self.persist(&next).await?;
        *entries = next;
        Ok(Some(public))
    }

    /// 原子新增一批已驗證且不含機密的交換草稿。
    pub async fn import_new(
        &self,
        drafts: Vec<Draft>,
    ) -> io::Result<Result<Vec<PublicConnection>, Invalid>> {
        if drafts.is_empty() || drafts.len() > 100 {
            return Ok(Err(invalid("connections", "匯入須包含 1 至 100 筆連線。")));
        }
        for draft in &drafts {
            if draft.params.contains_key(KEY_ID) {
                return Ok(Err(invalid(KEY_ID, "匯入資料不可包含金鑰庫引用。")));
            }
            if draft
                .params
                .keys()
                .any(|key| SECRETS.contains(&key.as_str()))
            {
                return Ok(Err(invalid("params", "匯入資料不可包含機密欄位。")));
            }
            if let Err(error) = validate(draft) {
                return Ok(Err(error));
            }
        }
        let mut entries = self.entries.lock().await;
        let mut next = entries.clone();
        let mut created = Vec::with_capacity(drafts.len());
        for draft in drafts {
            let id = loop {
                let candidate = Uuid::new_v4().to_string();
                if !next.contains_key(&candidate) {
                    break candidate;
                }
            };
            let connection = Connection {
                id: id.clone(),
                name: draft.name.trim().to_owned(),
                protocol: draft.protocol,
                params: draft.params,
            };
            created.push(connection.public());
            next.insert(id, connection);
        }
        self.persist(&next).await?;
        *entries = next;
        Ok(Ok(created))
    }
    /// 原子重新命名具名群組；新名稱為空時移至未分類，保留 ID 與機密。
    pub async fn rename_group(&self, old: &str, new: &str) -> io::Result<Result<usize, Invalid>> {
        let old = old.trim();
        let new = new.trim();
        if old.is_empty()
            || old.contains('/')
            || new.contains('/')
            || new.chars().any(char::is_control)
            || new.chars().count() > 116
        {
            return Ok(Err(invalid(
                "group",
                "群組名稱不可超過 116 個字元，也不可含斜線或控制字元。",
            )));
        }
        let mut entries = self.entries.lock().await;
        let mut next = entries.clone();
        let mut count = 0;
        for entry in next.values_mut() {
            let Some((group, member)) = entry.name.split_once('/') else {
                continue;
            };
            if group.trim() != old {
                continue;
            }
            let member = member.trim();
            let name = if new.is_empty() {
                if member.is_empty() || member.contains('/') {
                    return Ok(Err(invalid(
                        "group",
                        "部分連線名稱為空或含斜線，請先逐筆修改後再移至未分類。",
                    )));
                }
                member.to_string()
            } else {
                format!("{new} / {member}")
            };
            if name.chars().count() > 120 {
                return Ok(Err(invalid(
                    "group",
                    "新群組名稱會使部分連線名稱超過 120 個字元。",
                )));
            }
            entry.name = name;
            count += 1;
        }
        if count > 0 && old != new {
            self.persist(&next).await?;
            *entries = next;
        }
        Ok(Ok(count))
    }
    pub async fn delete(&self, id: &str) -> io::Result<bool> {
        let mut entries = self.entries.lock().await;
        let mut next = entries.clone();
        if next.remove(id).is_none() {
            return Ok(false);
        }
        self.persist(&next).await?;
        *entries = next;
        Ok(true)
    }

    async fn persist(&self, entries: &BTreeMap<String, Connection>) -> io::Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec_pretty(entries).map_err(io::Error::other)?);
        write_atomic(self.path.clone(), bytes).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rdp(params: &[(&str, &str)]) -> Draft {
        let mut map = BTreeMap::from([("hostname".to_string(), "h.example".to_string())]);
        map.extend(params.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        Draft {
            name: "rdp".into(),
            protocol: "rdp".into(),
            params: map,
        }
    }

    #[test]
    fn destination_change_detection_ignores_pins_and_case() {
        let a = BTreeMap::from([("hostname".to_string(), "Host".to_string())]);
        let mut b = a.clone();
        b.insert("host-key".into(), "pin".into());
        b.insert("hostname".into(), " host ".into());
        assert!(same_destination(&a, &b));
        b.insert("ignore-cert".into(), "true".into());
        assert!(!same_destination(&a, &b));
    }

    #[tokio::test]
    async fn changed_destination_does_not_retain_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).await.unwrap();
        let saved = store
            .save(None, rdp(&[("password", "secret")]))
            .await
            .unwrap()
            .unwrap();
        let changed = store
            .save(Some(&saved.id), rdp(&[("security", "tls")]))
            .await
            .unwrap()
            .unwrap();
        assert!(changed.configured_secrets.is_empty());
        assert!(!store
            .get(&saved.id)
            .await
            .unwrap()
            .params
            .contains_key("password"));
    }

    #[tokio::test]
    async fn ungroup_preserves_identity_and_rejects_ambiguous_names_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).await.unwrap();
        let mut draft = rdp(&[("password", "secret")]);
        draft.name = "機房 / 主機".into();
        let saved = store.save(None, draft).await.unwrap().unwrap();
        assert_eq!(store.rename_group("機房", "").await.unwrap().unwrap(), 1);
        let connection = store.get(&saved.id).await.unwrap();
        assert_eq!(connection.name, "主機");
        assert_eq!(connection.params["password"], "secret");

        let mut valid = rdp(&[]);
        valid.name = "另一組 / 正常".into();
        let valid = store.save(None, valid).await.unwrap().unwrap();
        let mut ambiguous = rdp(&[]);
        ambiguous.name = "另一組 / 子群 / 主機".into();
        store.save(None, ambiguous).await.unwrap().unwrap();
        assert!(store.rename_group("另一組", "").await.unwrap().is_err());
        assert_eq!(store.get(&valid.id).await.unwrap().name, "另一組 / 正常");
    }

    #[test]
    fn ignore_cert_without_pin_requires_nla() {
        for security in ["any", "tls"] {
            let draft = rdp(&[("ignore-cert", "true"), ("security", security)]);
            assert_eq!(validate(&draft).unwrap_err().field, "ignore-cert");
        }
        assert!(validate(&rdp(&[("ignore-cert", "true"), ("security", "nla")])).is_ok());
        assert!(validate(&rdp(&[("ignore-cert", "true")])).is_ok());
        let pin = "ab".repeat(32);
        assert!(validate(&rdp(&[
            ("ignore-cert", "true"),
            ("security", "any"),
            ("server-cert-sha256", &pin)
        ]))
        .is_ok());
    }

    #[tokio::test]
    async fn secrets_are_preserved_cleared_and_never_returned() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).await.unwrap();
        let mut draft = rdp(&[("password", "secret")]);
        let saved = store.save(None, draft).await.unwrap().unwrap();
        assert!(!saved.params.contains_key("password"));
        assert_eq!(saved.configured_secrets, ["password"]);
        draft = rdp(&[]);
        let saved = store.save(Some(&saved.id), draft).await.unwrap().unwrap();
        assert_eq!(saved.configured_secrets, ["password"]);
        let draft = rdp(&[("password", "")]);
        let saved = store.save(Some(&saved.id), draft).await.unwrap().unwrap();
        assert!(saved.configured_secrets.is_empty());
        assert_eq!(store.get(&saved.id).await.unwrap().params["password"], "");
    }

    #[tokio::test]
    async fn list_existing_filters_secrets_without_creating_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert_eq!(
            Store::list_existing(missing.clone())
                .await
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert!(!missing.exists());
        let store = Store::open(dir.path().into()).await.unwrap();
        let saved = store
            .save(None, rdp(&[("password", "test-secret")]))
            .await
            .unwrap()
            .unwrap();
        let entries = Store::list_existing(dir.path().into()).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].params.contains_key("password"));
        assert_eq!(entries[0].configured_secrets, ["password"]);
        let connection = Store::get_existing(dir.path().into(), saved.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(connection.params["password"], "test-secret");
        assert!(Store::get_existing(dir.path().into(), "missing".into())
            .await
            .unwrap()
            .is_none());
    }

    fn draft(protocol: &str, params: &[(&str, &str)]) -> Draft {
        let mut draft = rdp(params);
        draft.protocol = protocol.into();
        draft
    }

    #[test]
    fn key_reference_is_ssh_only_exclusive_and_a_uuid() {
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        assert!(validate(&draft("ssh", &[(KEY_ID, id)])).is_ok());
        for protocol in ["rdp", "vnc", "telnet"] {
            let error = validate(&draft(protocol, &[(KEY_ID, id)])).unwrap_err();
            assert_eq!(error.field, KEY_ID);
        }
        for secret in SECRETS {
            for value in ["value", ""] {
                let both = draft("ssh", &[(KEY_ID, id), (secret, value)]);
                assert_eq!(validate(&both).unwrap_err().field, KEY_ID);
            }
        }
        for bad in [
            "",
            "abc",
            "0f8fad5bd9cb469fa16570867728950e",
            "0F8FAD5B-D9CB-469F-A165-70867728950E",
            "{0f8fad5b-d9cb-469f-a165-70867728950e}",
            "../keys",
        ] {
            let error = validate(&draft("ssh", &[(KEY_ID, bad)])).unwrap_err();
            assert_eq!(error.field, KEY_ID, "accepted {bad}");
        }
    }

    #[tokio::test]
    async fn legacy_data_without_key_vault_behaves_as_before() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("connections.json"),
            r#"{"legacy":{"id":"legacy","name":"old","protocol":"ssh",
                "params":{"hostname":"h.example","private-key":"inline-key"}}}"#,
        )
        .unwrap();
        let store = Store::open(dir.path().into()).await.unwrap();
        let listed = store.list().await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].configured_secrets, ["private-key"]);
        let saved = store
            .save(Some("legacy"), draft("ssh", &[]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.configured_secrets, ["private-key"]);
        assert!(!saved.params.contains_key(KEY_ID));
        assert_eq!(
            store.get("legacy").await.unwrap().params["private-key"],
            "inline-key"
        );
        assert!(!dir.path().join("keys.json").exists());
        let keys = keys::KeyStore::open(dir.path().into()).await.unwrap();
        assert!(keys.list().await.is_empty());
        assert!(!dir.path().join("keys.json").exists());
    }

    #[tokio::test]
    async fn import_new_rejects_key_references() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).await.unwrap();
        let entry = draft("ssh", &[(KEY_ID, "0f8fad5b-d9cb-469f-a165-70867728950e")]);
        let error = store.import_new(vec![entry]).await.unwrap().err().unwrap();
        assert_eq!(error.field, KEY_ID);
        assert!(store.list().await.is_empty());
    }
}
