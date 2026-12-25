//! `/api/keys`：SSH 私鑰庫。
//!
//! 私鑰與密語只寫不讀：回應只含 [`PublicKey`] 中繼資料。錯誤訊息一律是固定
//! 文字，日誌只記金鑰 ID；不得加入任何取自請求內容的字串。

use crate::{
    store::keys::{
        DeleteError, NewKey, NewSecret, PublicKey, KEY_ID, MAX_PASSPHRASE_BYTES,
        MAX_PRIVATE_KEY_BYTES,
    },
    ApiError, App, AuthorizedSameOrigin,
};
use axum::{
    extract::{rejection::JsonRejection, FromRequestParts, Path, State},
    http::{request::Parts, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::OwnedSemaphorePermit;
use zeroize::Zeroize;

/// 金鑰庫的項目上限。
pub(crate) const MAX_KEYS: usize = 100;
/// 同時解析私鑰的請求上限。
pub(crate) const MAX_CONCURRENT_KEY_PARSES: usize = 4;

/// 通過驗證且取得解析額度；在讀取請求內容之前檢查。
pub(crate) struct KeyGuard(OwnedSemaphorePermit);

impl FromRequestParts<Arc<App>> for KeyGuard {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<App>,
    ) -> Result<Self, Self::Rejection> {
        let _ = AuthorizedSameOrigin::from_request_parts(parts, state).await?;
        state
            .key_parses
            .clone()
            .try_acquire_owned()
            .map(Self)
            .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "金鑰處理忙碌，請稍後再試"))
    }
}

/// 不實作 `Debug`：內容含機密。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeyBody {
    name: Option<String>,
    private_key: Option<String>,
    passphrase: Option<String>,
}

impl Drop for KeyBody {
    fn drop(&mut self) {
        self.private_key.zeroize();
        self.passphrase.zeroize();
    }
}

/// axum 預設的 JSON 錯誤會引述請求內容，這裡換成固定訊息。
fn body(body: Result<Json<KeyBody>, JsonRejection>) -> Result<KeyBody, ApiError> {
    body.map(|Json(body)| body).map_err(|rejection| {
        let status = rejection.status();
        ApiError::new(
            status,
            if status == StatusCode::PAYLOAD_TOO_LARGE {
                "請求內容過大"
            } else {
                "請求格式無效"
            },
        )
    })
}

fn field_error(status: StatusCode, field: &'static str, message: &'static str) -> ApiError {
    ApiError {
        status,
        message,
        field: Some(field),
        logged: false,
    }
}

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "找不到金鑰")
}

fn key_storage_error(error: std::io::Error) -> ApiError {
    tracing::error!("key storage failed: {error}");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "無法保存金鑰").logged()
}

/// 解析私鑰並組成儲存層輸入。解密在 blocking thread 進行，額度在解析
/// 結束時才釋放，即使用戶端已中斷。
async fn parse(
    permit: OwnedSemaphorePermit,
    private_key: String,
    passphrase: Option<String>,
) -> Result<NewSecret, ApiError> {
    let mut secret = NewSecret {
        private_key,
        passphrase: passphrase.filter(|p| !p.is_empty()),
        algorithm: String::new(),
        fingerprint: String::new(),
    };
    if secret.private_key.len() > MAX_PRIVATE_KEY_BYTES || secret.private_key.contains('\0') {
        return Err(field_error(
            StatusCode::BAD_REQUEST,
            "private_key",
            "私鑰內容最大 64 KiB，且不可含 NUL 字元。",
        ));
    }
    if secret
        .passphrase
        .as_deref()
        .is_some_and(|p| p.len() > MAX_PASSPHRASE_BYTES || p.contains('\0'))
    {
        return Err(field_error(
            StatusCode::BAD_REQUEST,
            "passphrase",
            "密語最長 1024 bytes，且不可含 NUL 字元。",
        ));
    }
    let parsed = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        guacd::inspect_private_key(&secret.private_key, secret.passphrase.as_deref()).map(|info| {
            secret.algorithm = info.algorithm;
            secret.fingerprint = info.fingerprint;
            secret
        })
    })
    .await
    // 解析器若 panic，視為格式錯誤。
    .unwrap_or(Err(guacd::InspectError::InvalidFormat));
    parsed.map_err(|error| {
        let (field, message) = match error {
            guacd::InspectError::InvalidFormat => (
                "private_key",
                "無法讀取私鑰，請貼上完整的私鑰檔內容（OpenSSH、PEM 或 PuTTY 格式），不是公鑰。",
            ),
            guacd::InspectError::NeedsPassphrase => ("passphrase", "這把私鑰已加密，請輸入密語。"),
            guacd::InspectError::WrongPassphrase => {
                ("passphrase", "密語不正確；若私鑰未加密，請將密語留空。")
            }
            guacd::InspectError::UnsupportedAlgorithm => (
                "private_key",
                "不支援這種金鑰演算法，請改用 Ed25519、RSA 或 ECDSA。",
            ),
        };
        field_error(StatusCode::BAD_REQUEST, field, message)
    })
}

/// 名稱須唯一（去除前後空白、不分大小寫）。呼叫端須持有 `key_writes`。
fn check_unique(keys: &[PublicKey], name: &str, own_id: Option<&str>) -> Result<(), ApiError> {
    let wanted = name.trim().to_lowercase();
    if keys
        .iter()
        .any(|key| Some(key.id.as_str()) != own_id && key.name.to_lowercase() == wanted)
    {
        return Err(field_error(
            StatusCode::CONFLICT,
            "name",
            "已有同名的金鑰，請改用其他名稱。",
        ));
    }
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct KeyView {
    #[serde(flatten)]
    key: PublicKey,
    /// 引用這把金鑰的連線數。
    used_by: usize,
}

async fn usage(app: &App) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for mut connection in app.store.list().await {
        if let Some(id) = connection.params.remove(KEY_ID) {
            *counts.entry(id).or_insert(0) += 1;
        }
    }
    counts
}

async fn view(app: &App, key: PublicKey) -> KeyView {
    let used_by = usage(app).await.get(&key.id).copied().unwrap_or(0);
    KeyView { key, used_by }
}

pub(crate) async fn list(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Json<Vec<KeyView>>, ApiError> {
    app.auth.authorize(&headers).await?;
    let counts = usage(&app).await;
    Ok(Json(
        app.keys
            .list()
            .await
            .into_iter()
            .map(|key| KeyView {
                used_by: counts.get(&key.id).copied().unwrap_or(0),
                key,
            })
            .collect(),
    ))
}

pub(crate) async fn create(
    State(app): State<Arc<App>>,
    KeyGuard(permit): KeyGuard,
    request: Result<Json<KeyBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let mut request = body(request)?;
    let name = request.name.take().unwrap_or_default();
    let private_key = request.private_key.take().unwrap_or_default();
    if private_key.trim().is_empty() {
        return Err(field_error(
            StatusCode::BAD_REQUEST,
            "private_key",
            "請提供私鑰內容。",
        ));
    }
    let mut secret = parse(permit, private_key, request.passphrase.take()).await?;

    let _writes = app.key_writes.lock().await;
    let existing = app.keys.list().await;
    if existing.len() >= MAX_KEYS {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "金鑰數量已達上限（100 把），請先刪除不用的金鑰。",
        ));
    }
    check_unique(&existing, &name, None)?;
    let key = app
        .keys
        .create(NewKey {
            name,
            private_key: std::mem::take(&mut secret.private_key),
            passphrase: secret.passphrase.take(),
            algorithm: std::mem::take(&mut secret.algorithm),
            fingerprint: std::mem::take(&mut secret.fingerprint),
        })
        .await
        .map_err(key_storage_error)??;
    tracing::info!("key created: {}", key.id);
    Ok((StatusCode::CREATED, Json(KeyView { key, used_by: 0 })).into_response())
}

pub(crate) async fn update(
    State(app): State<Arc<App>>,
    KeyGuard(permit): KeyGuard,
    Path(id): Path<String>,
    request: Result<Json<KeyBody>, JsonRejection>,
) -> Result<Json<KeyView>, ApiError> {
    let mut request = body(request)?;
    let name = request.name.take();
    let passphrase = request.passphrase.take().filter(|p| !p.is_empty());
    let private_key = request
        .private_key
        .take()
        .filter(|key| !key.trim().is_empty());
    if !app.keys.list().await.iter().any(|key| key.id == id) {
        return Err(not_found());
    }
    // 先完成所有驗證再寫入，避免只改到一半。
    let secret = match private_key {
        Some(private_key) => Some(parse(permit, private_key, passphrase).await?),
        None if passphrase.is_some() => {
            return Err(field_error(
                StatusCode::BAD_REQUEST,
                "passphrase",
                "要更換密語，請一併提供私鑰內容。",
            ))
        }
        None => None,
    };

    let _writes = app.key_writes.lock().await;
    if let Some(name) = name {
        check_unique(&app.keys.list().await, &name, Some(&id))?;
        app.keys
            .rename(&id, &name)
            .await
            .map_err(key_storage_error)??
            .ok_or_else(not_found)?;
    }
    if let Some(secret) = secret {
        app.keys
            .replace_secret(&id, secret)
            .await
            .map_err(key_storage_error)??
            .ok_or_else(not_found)?;
    }
    let key = app
        .keys
        .list()
        .await
        .into_iter()
        .find(|key| key.id == id)
        .ok_or_else(not_found)?;
    tracing::info!("key updated: {}", key.id);
    Ok(Json(view(&app, key).await))
}

pub(crate) async fn remove(
    State(app): State<Arc<App>>,
    _auth: AuthorizedSameOrigin,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    match app.keys.delete(&id).await {
        Ok(()) => {
            tracing::info!("key deleted: {id}");
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(DeleteError::NotFound) => Err(not_found()),
        Err(DeleteError::InUse(used_by)) => Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "仍有連線使用這把金鑰，請先將這些連線改用其他驗證方式。",
                "used_by": used_by,
            })),
        )
            .into_response()),
        Err(DeleteError::Io(error)) => Err(key_storage_error(error)),
    }
}
