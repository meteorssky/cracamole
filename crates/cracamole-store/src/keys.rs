//! 金鑰庫：與 `connections.json` 同目錄的 `keys.json`。
//!
//! 本模組不解析金鑰內容；`algorithm` 與 `fingerprint` 由呼叫端提供。
//! 私鑰與密語目前以明文保存（Unix 權限 0600），只能經 [`KeyStore::get_secret`]
//! 取得供伺服器內部使用，不得出現在任何公開輸出、日誌或錯誤訊息。

use crate::{create_private_dir, invalid, read_private_json, write_atomic, Connection, Invalid};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

/// 連線引用金鑰庫項目的參數名稱。它不是機密，也不是 guacd 的參數。
pub const KEY_ID: &str = "key-id";

/// 名稱上限（bytes）。
pub const MAX_NAME_BYTES: usize = 128;
/// 私鑰內容上限。RSA-16384 的 PEM 約 13 KiB，64 KiB 保留充分餘裕；
/// 同時不超過連線參數的長度上限（`MAX_ELEMENT_LEN`），確保可注入連線。
pub const MAX_PRIVATE_KEY_BYTES: usize = 64 * 1024;
/// 密語上限（bytes）。
pub const MAX_PASSPHRASE_BYTES: usize = 1024;
/// 演算法名稱上限（bytes）。
pub const MAX_ALGORITHM_BYTES: usize = 64;
/// 指紋上限（bytes），含 `SHA256:` 前綴。
pub const MAX_FINGERPRINT_BYTES: usize = 128;
const FINGERPRINT_PREFIX: &str = "SHA256:";

const CORRUPT_KEYS: &str = "keys.json 格式無效，未做任何變更。";
const CORRUPT_CONNECTIONS: &str = "connections.json 格式無效，無法確認金鑰是否被引用。";

/// 讓「新增引用」與「刪除金鑰」在同一程序內互斥，避免留下指向不存在金鑰的連線。
/// 取得順序固定為本鎖先於 `Store`／`KeyStore` 各自的資料鎖。
pub(crate) static REFERENCES: Mutex<()> = Mutex::const_new(());

/// 金鑰庫項目種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyKind {
    #[serde(rename = "ssh-key")]
    SshKey,
}

/// 可回傳給前端的中繼資料，不含任何機密。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicKey {
    pub id: String,
    pub name: String,
    pub kind: KeyKind,
    pub algorithm: String,
    pub fingerprint: String,
    pub has_passphrase: bool,
    /// UTC，RFC 3339（秒）。
    pub created: String,
    pub updated: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// 含機密的金鑰，僅供伺服器內部使用；刻意不實作 `Serialize`。
#[derive(Debug, Clone)]
pub struct Key {
    pub info: PublicKey,
    private_key: Secret,
    passphrase: Option<Secret>,
}

impl Key {
    pub fn private_key(&self) -> &str {
        &self.private_key.0
    }

    pub fn passphrase(&self) -> Option<&str> {
        self.passphrase.as_ref().map(|s| s.0.as_str())
    }
}

/// 新增金鑰的輸入。
pub struct NewKey {
    pub name: String,
    pub private_key: String,
    pub passphrase: Option<String>,
    pub algorithm: String,
    pub fingerprint: String,
}

/// 更換金鑰內容的輸入；密語一併取代，`None` 表示新私鑰沒有密語。
pub struct NewSecret {
    pub private_key: String,
    pub passphrase: Option<String>,
    pub algorithm: String,
    pub fingerprint: String,
}

impl fmt::Debug for NewKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewKey")
            .field("name", &self.name)
            .field("algorithm", &self.algorithm)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for NewSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSecret")
            .field("algorithm", &self.algorithm)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl Drop for NewKey {
    fn drop(&mut self) {
        self.private_key.zeroize();
        self.passphrase.zeroize();
    }
}

impl Drop for NewSecret {
    fn drop(&mut self) {
        self.private_key.zeroize();
        self.passphrase.zeroize();
    }
}

/// 引用某把金鑰的連線。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyUsage {
    pub id: String,
    pub name: String,
}

#[derive(Debug)]
pub enum DeleteError {
    NotFound,
    /// 仍被這些連線引用，未刪除。
    InUse(Vec<KeyUsage>),
    Io(io::Error),
}

impl fmt::Display for DeleteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("找不到這把金鑰。"),
            Self::InUse(used) => write!(f, "仍有 {} 個連線使用這把金鑰。", used.len()),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for DeleteError {}

/// `keys.json` 的磁碟格式。
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    name: String,
    kind: KeyKind,
    algorithm: String,
    fingerprint: String,
    private_key: Secret,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passphrase: Option<Secret>,
    created: String,
    updated: String,
}

impl Record {
    fn public(&self, id: &str) -> PublicKey {
        PublicKey {
            id: id.to_owned(),
            name: self.name.clone(),
            kind: self.kind,
            algorithm: self.algorithm.clone(),
            fingerprint: self.fingerprint.clone(),
            has_passphrase: self.passphrase.is_some(),
            created: self.created.clone(),
            updated: self.updated.clone(),
        }
    }
}

fn checked_name(name: &str) -> Result<String, Invalid> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_NAME_BYTES || name.chars().any(char::is_control) {
        return Err(invalid(
            "name",
            "請輸入 1 到 128 bytes 的金鑰名稱，且不可含控制字元。",
        ));
    }
    Ok(trimmed.to_owned())
}

fn check_secret(
    private_key: &str,
    passphrase: Option<&str>,
    algorithm: &str,
    fingerprint: &str,
) -> Result<(), Invalid> {
    if private_key.trim().is_empty()
        || private_key.len() > MAX_PRIVATE_KEY_BYTES
        || private_key.contains('\0')
    {
        return Err(invalid(
            "private_key",
            "請提供私鑰內容（最大 64 KiB），且不可含 NUL 字元。",
        ));
    }
    if passphrase.is_some_and(|p| p.len() > MAX_PASSPHRASE_BYTES || p.contains('\0')) {
        return Err(invalid(
            "passphrase",
            "密語最長 1024 bytes，且不可含 NUL 字元。",
        ));
    }
    if algorithm.is_empty()
        || algorithm.len() > MAX_ALGORITHM_BYTES
        || !algorithm.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(invalid("algorithm", "金鑰演算法名稱無效。"));
    }
    if fingerprint.len() > MAX_FINGERPRINT_BYTES
        || !fingerprint.bytes().all(|b| b.is_ascii_graphic())
        || fingerprint
            .strip_prefix(FINGERPRINT_PREFIX)
            .is_none_or(str::is_empty)
    {
        return Err(invalid("fingerprint", "金鑰指紋須為 SHA256: 開頭的指紋。"));
    }
    Ok(())
}

/// 將目前時間格式化為 `YYYY-MM-DDTHH:MM:SSZ`。
fn now() -> String {
    rfc3339(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    )
}

/// Howard Hinnant 的 civil-from-days 演算法（僅處理 1970 年以後）。
fn rfc3339(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

fn read_keys(path: &Path) -> io::Result<BTreeMap<String, Record>> {
    Ok(read_private_json(path, CORRUPT_KEYS)?.unwrap_or_default())
}

/// 供 `Store` 儲存連線前確認引用的金鑰存在；不建立任何檔案。
pub(crate) async fn exists(directory: PathBuf, id: String) -> io::Result<bool> {
    tokio::task::spawn_blocking(move || {
        Ok(read_keys(&directory.join("keys.json"))?.contains_key(&id))
    })
    .await
    .map_err(io::Error::other)?
}

/// 私鑰保存庫。
pub struct KeyStore {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, Record>>,
}

impl KeyStore {
    /// 開啟資料目錄中的金鑰庫；`keys.json` 不存在視為空，且不會建立它。
    pub async fn open(directory: PathBuf) -> io::Result<Self> {
        let path = directory.join("keys.json");
        let entries = tokio::task::spawn_blocking({
            let path = path.clone();
            move || {
                create_private_dir(path.parent().unwrap())?;
                read_keys(&path)
            }
        })
        .await
        .map_err(io::Error::other)??;
        Ok(Self {
            path,
            entries: Mutex::new(entries),
        })
    }

    pub async fn list(&self) -> Vec<PublicKey> {
        self.entries
            .lock()
            .await
            .iter()
            .map(|(id, record)| record.public(id))
            .collect()
    }

    /// 掃描 `directory` 的 `connections.json`，回傳引用此金鑰的連線。
    pub async fn used_by(directory: PathBuf, id: &str) -> io::Result<Vec<KeyUsage>> {
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let connections: BTreeMap<String, Connection> =
                read_private_json(&directory.join("connections.json"), CORRUPT_CONNECTIONS)?
                    .unwrap_or_default();
            Ok(connections
                .into_values()
                .filter(|c| c.params.get(KEY_ID) == Some(&id))
                .map(|c| KeyUsage {
                    id: c.id,
                    name: c.name,
                })
                .collect())
        })
        .await
        .map_err(io::Error::other)?
    }

    /// 取得含機密的金鑰，僅供伺服器內部使用。
    pub async fn get_secret(&self, id: &str) -> Option<Key> {
        self.entries.lock().await.get(id).map(|record| Key {
            info: record.public(id),
            private_key: record.private_key.clone(),
            passphrase: record.passphrase.clone(),
        })
    }

    pub async fn create(&self, mut new: NewKey) -> io::Result<Result<PublicKey, Invalid>> {
        let name = match checked_name(&new.name) {
            Ok(name) => name,
            Err(error) => return Ok(Err(error)),
        };
        if let Err(error) = check_secret(
            &new.private_key,
            new.passphrase.as_deref(),
            &new.algorithm,
            &new.fingerprint,
        ) {
            return Ok(Err(error));
        }
        let time = now();
        let record = Record {
            name,
            kind: KeyKind::SshKey,
            algorithm: std::mem::take(&mut new.algorithm),
            fingerprint: std::mem::take(&mut new.fingerprint),
            private_key: Secret(std::mem::take(&mut new.private_key)),
            passphrase: new
                .passphrase
                .take()
                .map(Secret)
                .filter(|p| !p.0.is_empty()),
            created: time.clone(),
            updated: time,
        };
        let mut entries = self.entries.lock().await;
        let mut next = entries.clone();
        let id = loop {
            let candidate = Uuid::new_v4().to_string();
            if !next.contains_key(&candidate) {
                break candidate;
            }
        };
        let public = record.public(&id);
        next.insert(id, record);
        self.persist(&next).await?;
        *entries = next;
        Ok(Ok(public))
    }

    /// 改名；ID 與引用關係不變。找不到時回傳 `Ok(Ok(None))`。
    pub async fn rename(
        &self,
        id: &str,
        name: &str,
    ) -> io::Result<Result<Option<PublicKey>, Invalid>> {
        let name = match checked_name(name) {
            Ok(name) => name,
            Err(error) => return Ok(Err(error)),
        };
        self.update(id, |record| record.name = name).await.map(Ok)
    }

    /// 更換私鑰內容與中繼資料；ID、名稱與引用關係不變。找不到時回傳 `Ok(Ok(None))`。
    pub async fn replace_secret(
        &self,
        id: &str,
        mut new: NewSecret,
    ) -> io::Result<Result<Option<PublicKey>, Invalid>> {
        if let Err(error) = check_secret(
            &new.private_key,
            new.passphrase.as_deref(),
            &new.algorithm,
            &new.fingerprint,
        ) {
            return Ok(Err(error));
        }
        self.update(id, |record| {
            record.algorithm = std::mem::take(&mut new.algorithm);
            record.fingerprint = std::mem::take(&mut new.fingerprint);
            record.private_key = Secret(std::mem::take(&mut new.private_key));
            record.passphrase = new
                .passphrase
                .take()
                .map(Secret)
                .filter(|p| !p.0.is_empty());
        })
        .await
        .map(Ok)
    }

    /// 刪除未被任何連線引用的金鑰。無法讀取連線資料時拒絕刪除。
    pub async fn delete(&self, id: &str) -> Result<(), DeleteError> {
        let _references = REFERENCES.lock().await;
        let mut entries = self.entries.lock().await;
        let mut next = entries.clone();
        if next.remove(id).is_none() {
            return Err(DeleteError::NotFound);
        }
        let directory = self.path.parent().unwrap().to_path_buf();
        let used = Self::used_by(directory, id)
            .await
            .map_err(DeleteError::Io)?;
        if !used.is_empty() {
            return Err(DeleteError::InUse(used));
        }
        self.persist(&next).await.map_err(DeleteError::Io)?;
        *entries = next;
        Ok(())
    }

    async fn update(
        &self,
        id: &str,
        change: impl FnOnce(&mut Record),
    ) -> io::Result<Option<PublicKey>> {
        let mut entries = self.entries.lock().await;
        let mut next = entries.clone();
        let Some(record) = next.get_mut(id) else {
            return Ok(None);
        };
        change(record);
        record.updated = now();
        let public = record.public(id);
        self.persist(&next).await?;
        *entries = next;
        Ok(Some(public))
    }

    async fn persist(&self, entries: &BTreeMap<String, Record>) -> io::Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec_pretty(entries).map_err(io::Error::other)?);
        write_atomic(self.path.clone(), bytes).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Draft, Store};
    use std::sync::Arc;

    const PRIVATE: &str = "FAKE-PRIVATE-KEY-MATERIAL";
    const PASSPHRASE: &str = "fake-passphrase-material";
    const FINGERPRINT: &str = "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";

    fn new_key(name: &str) -> NewKey {
        NewKey {
            name: name.into(),
            private_key: PRIVATE.into(),
            passphrase: Some(PASSPHRASE.into()),
            algorithm: "ssh-ed25519".into(),
            fingerprint: FINGERPRINT.into(),
        }
    }

    fn new_secret(private_key: &str) -> NewSecret {
        NewSecret {
            private_key: private_key.into(),
            passphrase: None,
            algorithm: "ssh-rsa".into(),
            fingerprint: "SHA256:replaced".into(),
        }
    }

    fn ssh(params: &[(&str, &str)]) -> Draft {
        let mut map = BTreeMap::from([("hostname".to_string(), "h.example".to_string())]);
        map.extend(params.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        Draft {
            name: "ssh".into(),
            protocol: "ssh".into(),
            params: map,
        }
    }

    async fn stores(dir: &tempfile::TempDir) -> (KeyStore, Store) {
        (
            KeyStore::open(dir.path().into()).await.unwrap(),
            Store::open(dir.path().into()).await.unwrap(),
        )
    }

    fn assert_no_secrets(text: &str) {
        assert!(!text.contains(PRIVATE), "private key leaked");
        assert!(!text.contains(PASSPHRASE), "passphrase leaked");
    }

    #[tokio::test]
    async fn create_rename_replace_delete_persist_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let keys = KeyStore::open(dir.path().into()).await.unwrap();
        assert!(keys.list().await.is_empty());
        assert!(!dir.path().join("keys.json").exists());

        let created = keys.create(new_key("  deploy  ")).await.unwrap().unwrap();
        assert_eq!(created.name, "deploy");
        assert_eq!(created.kind, KeyKind::SshKey);
        assert!(created.has_passphrase);
        assert_eq!(serde_json::to_value(&created).unwrap()["kind"], "ssh-key");

        let renamed = keys
            .rename(&created.id, "prod")
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "prod");
        assert_eq!(renamed.fingerprint, FINGERPRINT);
        assert_eq!(renamed.created, created.created);

        let keys = KeyStore::open(dir.path().into()).await.unwrap();
        let secret = keys.get_secret(&created.id).await.unwrap();
        assert_eq!(secret.private_key(), PRIVATE);
        assert_eq!(secret.passphrase(), Some(PASSPHRASE));
        assert_eq!(secret.info, renamed);

        let replaced = keys
            .replace_secret(&created.id, new_secret("OTHER-KEY"))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(replaced.name, "prod");
        assert_eq!(replaced.algorithm, "ssh-rsa");
        assert_eq!(replaced.fingerprint, "SHA256:replaced");
        assert!(!replaced.has_passphrase);
        let secret = keys.get_secret(&created.id).await.unwrap();
        assert_eq!(secret.private_key(), "OTHER-KEY");
        assert_eq!(secret.passphrase(), None);
        assert_no_secrets(&std::fs::read_to_string(dir.path().join("keys.json")).unwrap());

        keys.delete(&created.id).await.unwrap();
        assert!(KeyStore::open(dir.path().into())
            .await
            .unwrap()
            .list()
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn unknown_ids_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let keys = KeyStore::open(dir.path().into()).await.unwrap();
        assert!(keys.get_secret("missing").await.is_none());
        assert!(keys
            .rename("missing", "x")
            .await
            .unwrap()
            .unwrap()
            .is_none());
        assert!(keys
            .replace_secret("missing", new_secret("K"))
            .await
            .unwrap()
            .unwrap()
            .is_none());
        assert!(matches!(
            keys.delete("missing").await,
            Err(DeleteError::NotFound)
        ));
        assert!(!dir.path().join("keys.json").exists());
    }

    #[tokio::test]
    async fn empty_passphrase_means_none() {
        let dir = tempfile::tempdir().unwrap();
        let keys = KeyStore::open(dir.path().into()).await.unwrap();
        let mut new = new_key("k");
        new.passphrase = Some(String::new());
        let created = keys.create(new).await.unwrap().unwrap();
        assert!(!created.has_passphrase);
        assert!(keys
            .get_secret(&created.id)
            .await
            .unwrap()
            .passphrase()
            .is_none());
    }

    #[test]
    fn name_limits() {
        for good in ["a".to_string(), "a".repeat(128), "金".repeat(42)] {
            assert!(checked_name(&good).is_ok());
        }
        for bad in [
            String::new(),
            "   ".into(),
            "a".repeat(129),
            "金".repeat(43),
            "a\0b".into(),
            "a\nb".into(),
            "trailing\n".into(),
            "a\u{7f}".into(),
        ] {
            assert_eq!(checked_name(&bad).unwrap_err().field, "name");
        }
    }

    #[test]
    fn secret_and_metadata_limits() {
        let field = |key: &str, pass: Option<&str>, algorithm: &str, fingerprint: &str| {
            check_secret(key, pass, algorithm, fingerprint)
                .err()
                .map(|e| e.field)
        };
        let max_key = "k".repeat(MAX_PRIVATE_KEY_BYTES);
        let max_pass = "p".repeat(MAX_PASSPHRASE_BYTES);
        let max_algorithm = "a".repeat(MAX_ALGORITHM_BYTES);
        let max_fingerprint = format!("SHA256:{}", "f".repeat(MAX_FINGERPRINT_BYTES - 7));
        assert_eq!(
            field(&max_key, Some(&max_pass), &max_algorithm, &max_fingerprint),
            None
        );
        for key in ["", "  \n", "a\0", &format!("{max_key}k")] {
            assert_eq!(field(key, None, "a", FINGERPRINT), Some("private_key"));
        }
        for pass in ["a\0", &format!("{max_pass}p")] {
            assert_eq!(field("k", Some(pass), "a", FINGERPRINT), Some("passphrase"));
        }
        for algorithm in ["", "a b", "a\n", &format!("{max_algorithm}a")] {
            assert_eq!(field("k", None, algorithm, FINGERPRINT), Some("algorithm"));
        }
        for fingerprint in [
            "",
            "SHA256:",
            "MD5:aa",
            "sha256:aa",
            "SHA256:a b",
            &format!("{max_fingerprint}f"),
        ] {
            assert_eq!(field("k", None, "a", fingerprint), Some("fingerprint"));
        }
    }

    #[tokio::test]
    async fn invalid_input_is_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let keys = KeyStore::open(dir.path().into()).await.unwrap();
        assert!(keys.create(new_key("")).await.unwrap().is_err());
        let mut bad = new_key("k");
        bad.fingerprint = "nope".into();
        assert!(keys.create(bad).await.unwrap().is_err());
        assert!(keys.list().await.is_empty());
        assert!(!dir.path().join("keys.json").exists());

        let created = keys.create(new_key("k")).await.unwrap().unwrap();
        assert!(keys.rename(&created.id, "a\0").await.unwrap().is_err());
        assert!(keys
            .replace_secret(&created.id, new_secret(""))
            .await
            .unwrap()
            .is_err());
        assert_eq!(keys.list().await, [created]);
    }

    #[tokio::test]
    async fn referenced_key_cannot_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, store) = stores(&dir).await;
        let used = keys.create(new_key("used")).await.unwrap().unwrap();
        let unused = keys.create(new_key("unused")).await.unwrap().unwrap();
        let mut expected = Vec::new();
        for name in ["one", "two"] {
            let mut draft = ssh(&[(KEY_ID, &used.id)]);
            draft.name = name.into();
            let saved = store.save(None, draft).await.unwrap().unwrap();
            expected.push(KeyUsage {
                id: saved.id,
                name: name.into(),
            });
        }
        store.save(None, ssh(&[])).await.unwrap().unwrap();
        expected.sort_by(|a, b| a.id.cmp(&b.id));

        let found = KeyStore::used_by(dir.path().into(), &used.id)
            .await
            .unwrap();
        assert_eq!(found, expected);
        assert!(KeyStore::used_by(dir.path().into(), &unused.id)
            .await
            .unwrap()
            .is_empty());

        match keys.delete(&used.id).await {
            Err(DeleteError::InUse(list)) => assert_eq!(list, expected),
            other => panic!("expected InUse, got {other:?}"),
        }
        assert!(keys.get_secret(&used.id).await.is_some());
        keys.delete(&unused.id).await.unwrap();

        for usage in &expected {
            assert!(store.delete(&usage.id).await.unwrap());
        }
        keys.delete(&used.id).await.unwrap();
    }

    #[tokio::test]
    async fn saving_a_reference_to_a_missing_key_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, store) = stores(&dir).await;
        let missing = Uuid::new_v4().to_string();
        let error = store
            .save(None, ssh(&[(KEY_ID, &missing)]))
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let invalid = error.get_ref().unwrap().downcast_ref::<Invalid>().unwrap();
        assert_eq!(invalid.field, KEY_ID);
        assert!(store.list().await.is_empty());

        let key = keys.create(new_key("k")).await.unwrap().unwrap();
        let saved = store
            .save(None, ssh(&[(KEY_ID, &key.id)]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.params[KEY_ID], key.id);
        assert!(saved.configured_secrets.is_empty());
        assert!(store
            .save(Some(&saved.id), ssh(&[(KEY_ID, &missing)]))
            .await
            .is_err());
        assert_eq!(store.get(&saved.id).await.unwrap().params[KEY_ID], key.id);
    }

    #[tokio::test]
    async fn save_enforces_exclusivity_and_drops_stored_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, store) = stores(&dir).await;
        let key = keys.create(new_key("k")).await.unwrap().unwrap();
        let inline = store
            .save(
                None,
                ssh(&[("private-key", "inline"), ("passphrase", "inline-pass")]),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(store
            .save(
                Some(&inline.id),
                ssh(&[(KEY_ID, &key.id), ("password", "x")])
            )
            .await
            .is_err());

        let switched = store
            .save(Some(&inline.id), ssh(&[(KEY_ID, &key.id)]))
            .await
            .unwrap()
            .unwrap();
        assert!(switched.configured_secrets.is_empty());
        let params = store.get(&inline.id).await.unwrap().params;
        assert!(!params.contains_key("private-key"));
        assert!(!params.contains_key("passphrase"));
    }

    #[tokio::test]
    async fn key_reference_survives_destination_change() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, store) = stores(&dir).await;
        let key = keys.create(new_key("k")).await.unwrap().unwrap();
        let saved = store
            .save(None, ssh(&[(KEY_ID, &key.id)]))
            .await
            .unwrap()
            .unwrap();
        let moved = store
            .save(
                Some(&saved.id),
                ssh(&[
                    (KEY_ID, &key.id),
                    ("hostname", "other.example"),
                    ("port", "2222"),
                ]),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(moved.params[KEY_ID], key.id);
        assert_eq!(moved.params["hostname"], "other.example");
    }

    #[tokio::test]
    async fn concurrent_delete_and_reference_never_dangle() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, store) = stores(&dir).await;
        for _ in 0..10 {
            let key = keys.create(new_key("k")).await.unwrap().unwrap();
            let (saved, deleted) = tokio::join!(
                store.save(None, ssh(&[(KEY_ID, &key.id)])),
                keys.delete(&key.id)
            );
            assert_ne!(saved.is_ok(), deleted.is_ok());
            assert_eq!(saved.is_ok(), keys.get_secret(&key.id).await.is_some());
        }
    }

    #[tokio::test]
    async fn secrets_never_appear_in_public_output() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, store) = stores(&dir).await;
        let public = keys.create(new_key("k")).await.unwrap().unwrap();
        let connection = store
            .save(None, ssh(&[(KEY_ID, &public.id)]))
            .await
            .unwrap()
            .unwrap();
        assert_no_secrets(&format!("{public:?}"));
        assert_no_secrets(&serde_json::to_string(&public).unwrap());
        assert_no_secrets(&serde_json::to_string(&keys.list().await).unwrap());
        assert_no_secrets(&format!("{:?}", keys.get_secret(&public.id).await.unwrap()));
        assert_no_secrets(&format!("{:?}", new_key("k")));
        assert_no_secrets(&format!("{:?}", new_secret(PRIVATE)));
        assert_no_secrets(&serde_json::to_string(&connection).unwrap());
        assert_no_secrets(&serde_json::to_string(&store.list().await).unwrap());
        let used = KeyStore::used_by(dir.path().into(), &public.id)
            .await
            .unwrap();
        assert_no_secrets(&format!("{used:?}"));
        assert_no_secrets(&serde_json::to_string(&used).unwrap());
        let error = keys.delete(&public.id).await.unwrap_err();
        assert_no_secrets(&format!("{error:?} {error}"));
    }

    #[tokio::test]
    async fn corrupt_files_fail_without_being_overwritten_or_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.json");
        // 型別錯誤的 serde 訊息會引述原值，必須被固定訊息取代。
        for content in [
            format!("{{\"x\": \"{PRIVATE}\"}}"),
            format!("{{\"x\": {{\"kind\": \"{PRIVATE}\"}}}}"),
            "not json".to_string(),
        ] {
            std::fs::write(&path, &content).unwrap();
            let error = KeyStore::open(dir.path().into()).await.err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_no_secrets(&format!("{error:?} {error}"));
            let store = Store::open(dir.path().into()).await.unwrap();
            let id = Uuid::new_v4().to_string();
            assert!(store.save(None, ssh(&[(KEY_ID, &id)])).await.is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        }
    }

    #[tokio::test]
    async fn unreadable_connections_block_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let keys = KeyStore::open(dir.path().into()).await.unwrap();
        let key = keys.create(new_key("k")).await.unwrap().unwrap();
        std::fs::write(dir.path().join("connections.json"), "broken").unwrap();
        assert!(matches!(
            keys.delete(&key.id).await,
            Err(DeleteError::Io(_))
        ));
        assert!(keys.get_secret(&key.id).await.is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_creates_are_not_lost_and_leave_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(KeyStore::open(dir.path().into()).await.unwrap());
        let tasks: Vec<_> = (0..20)
            .map(|i| {
                let keys = keys.clone();
                tokio::spawn(async move {
                    keys.create(new_key(&format!("k{i}")))
                        .await
                        .unwrap()
                        .unwrap()
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
        let reopened = KeyStore::open(dir.path().into()).await.unwrap();
        assert_eq!(reopened.list().await.len(), 20);
        let files: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, ["keys.json"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn key_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("data");
        let keys = KeyStore::open(dir.clone()).await.unwrap();
        keys.create(new_key("k")).await.unwrap().unwrap();
        let path = dir.join("keys.json");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&path), 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        KeyStore::open(dir).await.unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn timestamps_are_rfc3339_utc() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_827_696), "2000-02-29T12:34:56Z");
        assert_eq!(rfc3339(1_798_761_599), "2026-12-31T23:59:59Z");
    }
}
