//! 引用金鑰庫（`key-id`）的連線：桌面版拒絕連線，且不得發出任何網路嘗試。
use cracamole_desktop::{
    driver::{self, DriverError},
    session::{uses_key_vault, Session, KEY_VAULT_UNSUPPORTED},
};
use cracamole_store::Connection;
use std::{collections::BTreeMap, net::TcpListener};

fn connection(port: u16) -> Connection {
    Connection {
        id: "vault".into(),
        name: "vault".into(),
        protocol: "ssh".into(),
        params: BTreeMap::from([
            ("hostname".into(), "127.0.0.1".into()),
            ("port".into(), port.to_string()),
            ("username".into(), "fixture".into()),
            (
                "key-id".into(),
                "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
            ),
        ]),
    }
}

fn assert_never_dialled(listener: &TcpListener) {
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn key_vault_connections_are_refused_before_dialling() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let connection = connection(listener.local_addr().unwrap().port());

    let error = Session::connect(&connection, 640, 480).await.err();
    assert_eq!(error.as_deref(), Some(KEY_VAULT_UNSUPPORTED));

    let (_input, receiver) = tokio::sync::mpsc::channel(4);
    let (frames, _) = tokio::sync::watch::channel(None);
    let (clipboard, _) = tokio::sync::watch::channel(None);
    let result = driver::run(
        &connection,
        640,
        480,
        receiver,
        frames,
        clipboard,
        tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(&result, Err(DriverError::Other(message)) if message == KEY_VAULT_UNSUPPORTED),
        "unexpected result: {result:?}"
    );
    assert_never_dialled(&listener);
}

#[test]
fn only_the_key_id_parameter_marks_a_vault_connection() {
    let mut params = connection(22).params;
    assert!(uses_key_vault(&params));
    params.insert("key-id".into(), String::new());
    assert!(uses_key_vault(&params));
    params.remove("key-id");
    params.insert("private-key".into(), "inline".into());
    assert!(!uses_key_vault(&params));
}
