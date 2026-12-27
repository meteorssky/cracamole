//! 金鑰庫 API 與隧道注入。案例編號 S1–S10 見金鑰庫計劃 §5.1。
//! 所有經 `common::send` 的回應都會斷言不含私鑰、PEM 標記與密語（S1、S10）。

mod common;

use axum::{body::Body, http::StatusCode};
use common::*;
use serde_json::{json, Value};
use std::time::Duration;

fn assert_error(result: (StatusCode, Value), status: StatusCode, field: Option<&str>) -> String {
    let (actual, value) = result;
    assert_eq!(actual, status, "{value}");
    assert_eq!(value["field"].as_str(), field, "{value}");
    let message = value["error"].as_str().expect("error message").to_owned();
    // S10：不含檔案路徑。
    for marker in [
        "keys.json",
        "connections.json",
        ".rs",
        ":\\",
        "/tmp",
        "/home",
    ] {
        assert!(!message.contains(marker), "{message}");
    }
    message
}

#[tokio::test]
async fn crud_returns_metadata_only() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    assert_eq!(
        client.call("GET", "/api/keys", None).await,
        (StatusCode::OK, json!([]))
    );

    let created = client.add_key("  deploy  ", ED25519, None).await;
    let id = created["id"].as_str().unwrap().to_owned();
    let path = format!("/api/keys/{id}");
    assert_eq!(created["name"], "deploy");
    assert_eq!(created["kind"], "ssh-key");
    assert_eq!(created["algorithm"], "ssh-ed25519");
    assert_eq!(created["fingerprint"], ED25519_FINGERPRINT);
    assert_eq!(created["has_passphrase"], false);
    assert_eq!(created["used_by"], 0);
    let mut fields: Vec<_> = created.as_object().unwrap().keys().cloned().collect();
    fields.sort();
    assert_eq!(
        fields,
        [
            "algorithm",
            "created",
            "fingerprint",
            "has_passphrase",
            "id",
            "kind",
            "name",
            "updated",
            "used_by"
        ]
    );
    let (status, list) = client.call("GET", "/api/keys", None).await;
    assert_eq!((status, list), (StatusCode::OK, json!([created])));

    // 更換內容後指紋、演算法、密語狀態更新，名稱不變。
    let (status, replaced) = client
        .call(
            "PUT",
            &path,
            Some(json!({"private_key":ED25519_ENCRYPTED,"passphrase":PASSPHRASE})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["name"], "deploy");
    assert_ne!(replaced["fingerprint"], created["fingerprint"]);
    assert_eq!(replaced["has_passphrase"], true);
    let (status, replaced) = client
        .call(
            "PUT",
            &path,
            Some(json!({"name":"rsa key","private_key":RSA,"passphrase":""})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["algorithm"], "ssh-rsa");
    assert_eq!(replaced["name"], "rsa key");
    assert_eq!(replaced["has_passphrase"], false);

    // 空白或省略的私鑰＝不更換。
    for body in [
        json!({"name":"renamed"}),
        json!({"name":"renamed","private_key":"","passphrase":""}),
        json!({"private_key":"  \n"}),
        json!({}),
    ] {
        let (status, value) = client.call("PUT", &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["name"], "renamed");
        assert_eq!(value["fingerprint"], replaced["fingerprint"]);
    }

    assert_eq!(
        client.call("DELETE", &path, None).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    assert_error(
        client.call("DELETE", &path, None).await,
        StatusCode::NOT_FOUND,
        None,
    );
    assert_error(
        client
            .call("PUT", &path, Some(json!({"name":"gone"})))
            .await,
        StatusCode::NOT_FOUND,
        None,
    );
}

#[tokio::test]
async fn rejected_input_names_the_field_and_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let truncated = &ED25519[..ED25519.len() / 2];
    let long_passphrase = WRONG_PASSPHRASE.repeat(100);
    let too_long_key = format!("{ED25519}{}", "A".repeat(64 * 1024));
    let nul_key = format!("{ED25519}\0");
    let cases = [
        (json!({"name":"k"}), "private_key"),
        (json!({"name":"k","private_key":"  "}), "private_key"),
        (json!({"name":"k","private_key":"not a key"}), "private_key"),
        (json!({"name":"k","private_key":truncated}), "private_key"),
        (
            json!({"name":"k","private_key":"-----BEGIN RSA PRIVATE KEY-----\n!!!\n"}),
            "private_key",
        ),
        (json!({"name":"k","private_key":nul_key}), "private_key"),
        (
            json!({"name":"k","private_key":too_long_key}),
            "private_key",
        ),
        (
            json!({"name":"k","private_key":ED25519_ENCRYPTED}),
            "passphrase",
        ),
        (
            json!({"name":"k","private_key":ED25519_ENCRYPTED,"passphrase":WRONG_PASSPHRASE}),
            "passphrase",
        ),
        (
            json!({"name":"k","private_key":ED25519,"passphrase":long_passphrase}),
            "passphrase",
        ),
        (
            json!({"name":"k","private_key":ED25519,"passphrase":"a\u{0}b"}),
            "passphrase",
        ),
        (json!({"private_key":ED25519}), "name"),
        (json!({"name":"   ","private_key":ED25519}), "name"),
        (json!({"name":"a\u{0}b","private_key":ED25519}), "name"),
        (json!({"name":"a\nb","private_key":ED25519}), "name"),
        (
            json!({"name":"n".repeat(129),"private_key":ED25519}),
            "name",
        ),
    ];
    for (body, field) in cases {
        assert_error(
            client.call("POST", "/api/keys", Some(body)).await,
            StatusCode::BAD_REQUEST,
            Some(field),
        );
    }
    assert_eq!(client.call("GET", "/api/keys", None).await.1, json!([]));
    assert!(!dir.path().join("keys.json").exists());

    // PUT 失敗時不做任何變更（含同一請求中的改名）。
    let created = client.add_key("k", ED25519, None).await;
    let path = format!("/api/keys/{}", created["id"].as_str().unwrap());
    for (body, field) in [
        (
            json!({"name":"other","private_key":"garbage"}),
            "private_key",
        ),
        (
            json!({"name":"other","private_key":ED25519_ENCRYPTED}),
            "passphrase",
        ),
        (
            json!({"name":"other","passphrase":PASSPHRASE}),
            "passphrase",
        ),
        (json!({"name":"","private_key":RSA}), "name"),
        (json!({"name":"a\u{0}"}), "name"),
    ] {
        assert_error(
            client.call("PUT", &path, Some(body)).await,
            StatusCode::BAD_REQUEST,
            Some(field),
        );
    }
    assert_eq!(
        client.call("GET", "/api/keys", None).await.1,
        json!([created])
    );
}

/// S1／S7：JSON 解析錯誤不得引述請求內容，超大 body 被拒絕。
#[tokio::test]
async fn malformed_and_oversized_bodies_are_rejected_without_echo() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let created = client.add_key("k", ED25519, None).await;
    let path = format!("/api/keys/{}", created["id"].as_str().unwrap());
    let bodies = [
        format!("{{\"private_key\":{}", json!(ED25519)),
        ED25519.to_owned(),
        // 型別錯誤時 serde 原文會引述值；未知欄位會引述欄位名稱。
        json!(PASSPHRASE).to_string(),
        json!({"name":"x","private_key":[ED25519]}).to_string(),
        json!({"name":"x", PASSPHRASE: 1}).to_string(),
        json!({"name":{"-----BEGIN": PASSPHRASE}}).to_string(),
    ];
    for (method, target) in [("POST", "/api/keys"), ("PUT", path.as_str())] {
        for body in &bodies {
            let (status, value) = client.raw(method, target, Body::from(body.clone())).await;
            assert!(status.is_client_error(), "{status} {value}");
            assert_eq!(value, json!({"error":"請求格式無效"}));
        }
        let huge = json!({"name":"x","private_key":"A".repeat(200 * 1024)}).to_string();
        let (status, value) = client.raw(method, target, Body::from(huge)).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(value, json!({"error":"請求內容過大"}));
    }
    assert_eq!(
        client.call("GET", "/api/keys", None).await.1,
        json!([created])
    );
}

/// S2：未登入、跨來源、已撤銷的 Session。
#[tokio::test]
async fn authentication_origin_and_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let created = client.add_key("k", ED25519, None).await;
    let path = format!("/api/keys/{}", created["id"].as_str().unwrap());
    let body = json!({"name":"x","private_key":RSA}).to_string();
    let endpoints = [
        ("GET", "/api/keys"),
        ("POST", "/api/keys"),
        ("PUT", path.as_str()),
        ("DELETE", path.as_str()),
    ];
    for (method, target) in endpoints {
        for cookie in [None, Some("cracamole_session=forged")] {
            let request = request(method, target, cookie, ORIGIN, Body::from(body.clone()));
            let (status, _, value) = send(&client.app, request).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method}");
            assert_eq!(value, json!({"error":"請先登入"}));
        }
        // GET 比照 /api/connections，只要求登入。
        if method != "GET" {
            let request = request(
                method,
                target,
                Some(&client.cookie),
                "https://attacker.invalid",
                Body::from(body.clone()),
            );
            let (status, _, value) = send(&client.app, request).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
            assert_eq!(value, json!({"error":"來源驗證失敗"}));
        }
    }
    assert_eq!(
        client.call("GET", "/api/keys", None).await.1,
        json!([created])
    );

    assert_eq!(
        client.call("POST", "/api/logout", None).await.0,
        StatusCode::NO_CONTENT
    );
    for (method, target) in endpoints {
        let (status, _) = client.raw(method, target, Body::from(body.clone())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method}");
    }
}

/// S2：私鑰解析端點有併發上限，超過時不讀取內容即回 429。
#[tokio::test]
async fn key_parsing_is_concurrency_limited() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let mut started = Some(started_tx);
        let body = Body::from_stream(futures_util::stream::poll_fn(move |_| {
            if let Some(started) = started.take() {
                let _ = started.send(());
            }
            std::task::Poll::<Option<Result<Vec<u8>, std::io::Error>>>::Pending
        }));
        let request = request("POST", "/api/keys", Some(&client.cookie), ORIGIN, body);
        let app = client.app.clone();
        held.push(tokio::spawn(async move { send(&app, request).await }));
        tokio::time::timeout(Duration::from_secs(5), started_rx)
            .await
            .unwrap()
            .unwrap();
    }
    let body = json!({"name":"k","private_key":ED25519});
    assert_error(
        client.call("POST", "/api/keys", Some(body)).await,
        StatusCode::TOO_MANY_REQUESTS,
        None,
    );
    for task in held {
        task.abort();
        let _ = task.await;
    }
    client.add_key("k", ED25519, None).await;
}

#[tokio::test]
async fn names_are_unique_ignoring_case_and_outer_spaces() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let first = client.add_key("Prod", ED25519, None).await;
    let second = client.add_key("Staging", ED25519, None).await;
    let second_path = format!("/api/keys/{}", second["id"].as_str().unwrap());
    for name in ["Prod", "  pROD ", "prod"] {
        assert_error(
            client
                .call(
                    "POST",
                    "/api/keys",
                    Some(json!({"name":name,"private_key":RSA})),
                )
                .await,
            StatusCode::CONFLICT,
            Some("name"),
        );
        assert_error(
            client
                .call("PUT", &second_path, Some(json!({"name":name})))
                .await,
            StatusCode::CONFLICT,
            Some("name"),
        );
    }
    // 自己改大小寫不算重複。
    let (status, value) = client
        .call(
            "PUT",
            &format!("/api/keys/{}", first["id"].as_str().unwrap()),
            Some(json!({"name":"PROD"})),
        )
        .await;
    assert_eq!(
        (status, value["name"].as_str()),
        (StatusCode::OK, Some("PROD"))
    );
}

#[tokio::test]
async fn key_count_is_limited() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    for index in 0..100 {
        client.add_key(&format!("key {index}"), ED25519, None).await;
    }
    let message = assert_error(
        client
            .call(
                "POST",
                "/api/keys",
                Some(json!({"name":"one more","private_key":ED25519})),
            )
            .await,
        StatusCode::CONFLICT,
        None,
    );
    assert!(message.contains("100"));
    let (_, list) = client.call("GET", "/api/keys", None).await;
    assert_eq!(list.as_array().unwrap().len(), 100);
}

/// S5／S9：連線以 `key-id` 引用金鑰。
#[tokio::test]
async fn connections_reference_keys_without_gaining_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let key = client.add_key("k", ED25519, None).await;
    let id = key["id"].as_str().unwrap().to_owned();

    for (params, field) in [
        (
            json!({"hostname":"h","key-id":"00000000-0000-4000-8000-000000000000"}),
            "key-id",
        ),
        (json!({"hostname":"h","key-id":""}), "key-id"),
        (
            json!({"hostname":"h","key-id":id,"private-key":"x"}),
            "key-id",
        ),
        (json!({"hostname":"h","key-id":id,"password":""}), "key-id"),
    ] {
        assert_error(
            client
                .call(
                    "POST",
                    "/api/connections",
                    Some(json!({"name":"c","protocol":"ssh","params":params})),
                )
                .await,
            StatusCode::BAD_REQUEST,
            Some(field),
        );
    }
    assert_error(
        client
            .call(
                "POST",
                "/api/connections",
                Some(json!({"name":"c","protocol":"rdp","params":{"hostname":"h","key-id":id}})),
            )
            .await,
        StatusCode::BAD_REQUEST,
        Some("key-id"),
    );

    // 內嵌私鑰改為引用：舊機密被捨棄。
    let inline = client
        .add_connection(
            "one",
            json!({"hostname":"h","private-key":"inline-key","passphrase":"inline-pass"}),
        )
        .await;
    let path = format!("/api/connections/{}", inline["id"].as_str().unwrap());
    let (status, updated) = client
        .call(
            "PUT",
            &path,
            Some(json!({"name":"one","protocol":"ssh","params":{"hostname":"h","key-id":id}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let stored = std::fs::read_to_string(dir.path().join("connections.json")).unwrap();
    assert!(!stored.contains("inline-key") && !stored.contains("inline-pass"));
    for value in [
        updated,
        client.call("GET", &path, None).await.1,
        client.call("GET", "/api/connections", None).await.1[0].clone(),
    ] {
        assert_eq!(value["params"]["key-id"], id.as_str());
        assert_eq!(value["configured_secrets"], json!([]));
    }
}

/// S8：刪除被引用的金鑰回 409 與引用清單；改名不影響引用。
#[tokio::test]
async fn referenced_key_cannot_be_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let key = client.add_key("k", ED25519, None).await;
    let id = key["id"].as_str().unwrap().to_owned();
    let path = format!("/api/keys/{id}");
    let params = json!({"hostname":"h","key-id":id});
    let one = client.add_connection("one", params.clone()).await;
    let two = client.add_connection("two", params).await;

    let (status, value) = client
        .call("PUT", &path, Some(json!({"name":"renamed"})))
        .await;
    assert_eq!((status, &value["used_by"]), (StatusCode::OK, &json!(2)));
    assert_eq!(
        client.call("GET", "/api/keys", None).await.1[0]["used_by"],
        2
    );

    let (status, value) = client.call("DELETE", &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(value["error"].as_str().is_some());
    let mut used: Vec<_> = value["used_by"].as_array().unwrap().clone();
    used.sort_by_key(|u| u["name"].as_str().unwrap().to_owned());
    assert_eq!(
        used,
        [
            json!({"id":one["id"],"name":"one"}),
            json!({"id":two["id"],"name":"two"})
        ]
    );
    for connection in [one, two] {
        let target = format!("/api/connections/{}", connection["id"].as_str().unwrap());
        assert_eq!(
            client.call("DELETE", &target, None).await.0,
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        client.call("DELETE", &path, None).await.0,
        StatusCode::NO_CONTENT
    );
}

/// 隧道注入：daemon 收到私鑰與密語、收不到 `key-id`；內嵌機密的連線不變。
#[tokio::test]
async fn tunnel_injects_the_referenced_key() {
    let dir = tempfile::tempdir().unwrap();
    let (backend, mut capture) = spy_daemon().await;
    let client = Client::login(app(dir.path(), backend).await).await;
    let key = client
        .add_key("k", ED25519_ENCRYPTED, Some(PASSPHRASE))
        .await;
    let vault = client
        .add_connection(
            "vault",
            json!({"hostname":"h","username":"u","key-id":key["id"]}),
        )
        .await;
    let inline = client
        .add_connection(
            "inline",
            json!({"hostname":"h2","password":"pw","private-key":"inline-key","passphrase":"inline-pass"}),
        )
        .await;

    client
        .open_tunnel(vault["id"].as_str().unwrap())
        .await
        .unwrap();
    let params = tokio::time::timeout(Duration::from_secs(5), capture.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(params.get("private-key"), Some(ED25519_ENCRYPTED));
    assert_eq!(params.get("passphrase"), Some(PASSPHRASE));
    assert_eq!(params.get("username"), Some("u"));
    assert_eq!(params.get("password"), None);
    assert_eq!(params.get("key-id"), None);

    client
        .open_tunnel(inline["id"].as_str().unwrap())
        .await
        .unwrap();
    let params = tokio::time::timeout(Duration::from_secs(5), capture.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(params.get("password"), Some("pw"));
    assert_eq!(params.get("private-key"), Some("inline-key"));
    assert_eq!(params.get("passphrase"), Some("inline-pass"));
}

/// S8／S10：金鑰檔被手動移除後，隧道給出可行動的錯誤。
#[tokio::test]
async fn tunnel_reports_a_missing_key() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::login(offline_app(dir.path()).await).await;
    let key = client.add_key("k", ED25519, None).await;
    let connection = client
        .add_connection("c", json!({"hostname":"h","key-id":key["id"]}))
        .await;
    std::fs::remove_file(dir.path().join("keys.json")).unwrap();
    let restarted = Client::login(offline_app(dir.path()).await).await;
    let (status, value) = restarted
        .open_tunnel(connection["id"].as_str().unwrap())
        .await
        .unwrap_err();
    assert_eq!(status, 409);
    assert_eq!(value, json!({"error":"金鑰已不存在，請編輯連線重新選擇"}));
}

#[tokio::test]
async fn corrupt_key_file_stops_startup_without_quoting_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("keys.json"), ED25519).unwrap();
    let error = cracamole_web::router(cracamole_web::WebConfig {
        username: "admin".into(),
        password: PASSWORD.into(),
        data_dir: dir.path().into(),
        secure_cookie: false,
        trusted_proxies: Vec::new(),
        allowed_hosts: Vec::new(),
        backend: "127.0.0.1:1"
            .parse::<std::net::SocketAddr>()
            .unwrap()
            .into(),
        shutdown: Default::default(),
        media_registry: Default::default(),
        max_file_bytes: cracamole_web::DEFAULT_MAX_FILE_BYTES,
        webrtc: cracamole_web::WebRtcConfig {
            enabled: false,
            turn: None,
        },
    })
    .await
    .unwrap_err();
    assert_no_secrets(&error);
}
