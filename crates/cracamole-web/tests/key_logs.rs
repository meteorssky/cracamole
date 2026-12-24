//! S3：trace 等級下跑完整流程，日誌緩衝區不得含私鑰或密語。
//! 獨立測試執行檔，因為 subscriber 是整個程序共用的。

mod common;

use common::*;
use serde_json::json;
use std::time::Duration;

#[tokio::test]
async fn trace_logs_never_contain_key_material() {
    guacd::logging::init(guacd::config::LogLevel::Trace);
    let dir = tempfile::tempdir().unwrap();
    let (backend, mut capture) = spy_daemon().await;
    let client = Client::login(app(dir.path(), backend).await).await;
    let key = client
        .add_key("k", ED25519_ENCRYPTED, Some(PASSPHRASE))
        .await;
    let path = format!("/api/keys/{}", key["id"].as_str().unwrap());
    for passphrase in [None, Some(WRONG_PASSPHRASE)] {
        client
            .call(
                "POST",
                "/api/keys",
                Some(json!({"name":"x","private_key":ED25519_ENCRYPTED,"passphrase":passphrase})),
            )
            .await;
    }
    let connection = client
        .add_connection("c", json!({"hostname":"h","key-id":key["id"]}))
        .await;
    client
        .open_tunnel(connection["id"].as_str().unwrap())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), capture.recv())
        .await
        .unwrap()
        .unwrap();
    client.call("DELETE", &path, None).await;
    client
        .call("PUT", &path, Some(json!({"private_key":RSA})))
        .await;

    let logs = guacd::logging::recent_logs(Some(10_000), None);
    assert!(logs
        .iter()
        .any(|entry| entry.message.contains("key created")));
    for entry in logs {
        assert_no_secrets(&entry.message);
        assert_no_secrets(&entry.raw);
    }
}
