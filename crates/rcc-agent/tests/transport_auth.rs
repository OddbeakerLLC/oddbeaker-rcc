//! Transport + auth integration test (no X server needed): correct token is
//! accepted, wrong token is rejected at the WebSocket upgrade, unknown methods
//! get METHOD_NOT_FOUND.

use std::time::Duration;

use rcc_core::{codes, methods, Response};
use rcc_transport::client;
use rcc_transport::server::{serve, serve_with_hooks, TlsIdentity};
use rcc_transport::PinStore;

async fn spawn_agent() -> (u16, String, tempdir::TempDir) {
    let dir = tempdir::TempDir::new();
    let identity = TlsIdentity::load_or_generate(&dir.path).unwrap();
    let token = rcc_transport::load_or_generate_token(&dir.path.join("token")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token_for_serve = token.clone();
    tokio::spawn(async move {
        let _ = serve(listener, &identity, &token_for_serve, |req| async move {
            match req.method.as_str() {
                methods::PING => Response::ok(
                    req.id,
                    serde_json::json!({ "version": rcc_core::PROTOCOL_VERSION, "agent": "test" }),
                ),
                _ => Response::err(req.id, codes::METHOD_NOT_FOUND, "nope"),
            }
        })
        .await;
    });
    // Give the accept loop a moment.
    tokio::time::sleep(Duration::from_millis(50)).await;
    (port, token, dir)
}

pub mod tempdir {
    use std::path::PathBuf;
    use std::process;

    pub struct TempDir {
        pub path: PathBuf,
    }

    impl TempDir {
        pub fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("rcc-test-{}-{}", process::id(), fastrand_id()));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Default for TempDir {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn fastrand_id() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }
}

async fn connect_with_token(port: u16, token: &str) -> Result<(), String> {
    let dir = tempdir::TempDir::new();
    let store = PinStore::default();
    let url = format!("wss://127.0.0.1:{port}");
    let outcome = client::connect(
        &url,
        token,
        "test-host",
        &store,
        &dir.path.join("pins.json"),
    )
    .await
    .map_err(|e| e.to_string())?;
    let mut conn = outcome.connection;
    let resp = conn
        .call(methods::PING, None)
        .await
        .map_err(|e| e.to_string())?;
    assert!(resp.error.is_none());
    assert_eq!(resp.result.unwrap()["agent"], "test");
    Ok(())
}

#[tokio::test]
async fn correct_token_is_accepted() {
    let (port, token, dir) = spawn_agent().await;
    connect_with_token(port, &token).await.unwrap();
    drop(dir);
}

#[tokio::test]
async fn wrong_token_is_rejected_before_any_rpc() {
    let (port, _token, _dir) = spawn_agent().await;
    let err = connect_with_token(port, "wrong-token").await.unwrap_err();
    assert!(err.contains("token"), "unexpected error: {err}");
}

#[tokio::test]
async fn unknown_method_gets_method_not_found() {
    let (port, token, _dir) = spawn_agent().await;
    let dir = tempdir::TempDir::new();
    let outcome = client::connect(
        &format!("wss://127.0.0.1:{port}"),
        &token,
        "test-host",
        &PinStore::default(),
        &dir.path.join("pins.json"),
    )
    .await
    .unwrap();
    let mut conn = outcome.connection;
    let resp = conn.call("bogus_method", None).await.unwrap();
    assert_eq!(resp.error.unwrap().code, codes::METHOD_NOT_FOUND);
}

#[tokio::test]
async fn pin_mismatch_is_refused_on_second_connect() {
    let (port, token, _dir) = spawn_agent().await;
    let dir = tempdir::TempDir::new();
    let pins = dir.path.join("pins.json");
    // First connect learns the pin.
    let outcome = client::connect(
        &format!("wss://127.0.0.1:{port}"),
        &token,
        "test-host",
        &PinStore::default(),
        &pins,
    )
    .await
    .unwrap();
    assert!(outcome.newly_pinned.is_some());
    // Second connect succeeds against the same cert.
    let store = PinStore::load(&pins);
    let outcome2 = client::connect(
        &format!("wss://127.0.0.1:{port}"),
        &token,
        "test-host",
        &store,
        &pins,
    )
    .await
    .unwrap();
    assert!(outcome2.newly_pinned.is_none());
    // A pin store with a wrong fingerprint must be refused.
    let mut bad = PinStore::load(&pins);
    bad.set(
        "test-host",
        "0000000000000000000000000000000000000000000000000000000000000000",
    );
    let outcome = client::connect(
        &format!("wss://127.0.0.1:{port}"),
        &token,
        "test-host",
        &bad,
        &pins,
    )
    .await;
    let err = match outcome {
        Ok(_) => panic!("connect with wrong pin should fail"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("fingerprint mismatch"),
        "unexpected: {err}"
    );
}

/// A plaintext client (http:// probe, port scanner) hitting the TLS port must
/// be classified as a harmless probe (debug-level log, peer addr captured) and
/// must not disturb the accept loop: a real client connects right after.
#[tokio::test]
async fn plaintext_probe_is_classified_and_server_survives() {
    use rcc_transport::server::is_plaintext_probe;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Classifier: the rustls deframer signature for non-TLS first bytes.
    let probe = rcc_transport::TransportError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "received corrupt message of type InvalidContentType",
    ));
    assert!(is_plaintext_probe(&probe));
    assert!(!is_plaintext_probe(&rcc_transport::TransportError::Auth(
        "bad token".into()
    )));

    let (port, token, _dir) = spawn_agent().await;
    // Fire a plaintext HTTP probe at the TLS port and drain until EOF (the
    // server drops the connection inside the failed TLS accept).
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: probe\r\n\r\n")
        .await
        .unwrap();
    s.flush().await.unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
    drop(s);
    // The accept loop survived the probe: a real TLS client still connects.
    connect_with_token(port, &token).await.unwrap();
}

/// Session hooks (M3 consent tracking): on_connect fires after auth passes,
/// on_disconnect when the connection ends; auth failures fire neither.
#[tokio::test]
async fn session_hooks_fire_on_connect_and_disconnect() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let dir = tempdir::TempDir::new();
    let identity = TlsIdentity::load_or_generate(&dir.path).unwrap();
    let token = rcc_transport::load_or_generate_token(&dir.path.join("token")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let connects = Arc::new(AtomicUsize::new(0));
    let disconnects = Arc::new(AtomicUsize::new(0));
    let hooks = rcc_transport::server::SessionHooks {
        on_connect: {
            let c = Arc::clone(&connects);
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            })
        },
        on_disconnect: {
            let d = Arc::clone(&disconnects);
            Arc::new(move || {
                d.fetch_add(1, Ordering::SeqCst);
            })
        },
    };
    let token_for_serve = token.clone();
    tokio::spawn(async move {
        let _ = serve_with_hooks(
            listener,
            &identity,
            &token_for_serve,
            |req| async move { Response::ok(req.id, serde_json::json!({})) },
            Some(hooks),
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Auth failure: no hook fires.
    let _ = connect_with_token(port, "wrong-token").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(connects.load(Ordering::SeqCst), 0);
    assert_eq!(disconnects.load(Ordering::SeqCst), 0);

    // Successful session: connect fires immediately, disconnect on close.
    let dir2 = tempdir::TempDir::new();
    let mut outcome = client::connect(
        &format!("wss://127.0.0.1:{port}"),
        &token,
        "test-host",
        &PinStore::default(),
        &dir2.path.join("pins.json"),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(connects.load(Ordering::SeqCst), 1);
    assert_eq!(disconnects.load(Ordering::SeqCst), 0);
    outcome.connection.close().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(disconnects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn probe_identifies_agent_and_reports_fingerprint() {
    let (port, _token, dir) = spawn_agent().await;
    let identity = rcc_transport::server::TlsIdentity::load_or_generate(&dir.path).unwrap();
    let probe = client::probe_agent(&format!("wss://127.0.0.1:{port}"), Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(
        probe,
        client::Probe::Agent {
            fingerprint: identity.fingerprint()
        }
    );
}

#[tokio::test]
async fn probe_classifies_non_agents_as_not_agent() {
    // A plain TCP listener that never speaks TLS.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            drop(sock);
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let probe = client::probe_agent(&format!("wss://127.0.0.1:{port}"), Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(probe, client::Probe::NotAgent);

    // A closed port (nothing listening).
    let probe = client::probe_agent("wss://127.0.0.1:1", Duration::from_millis(400))
        .await
        .unwrap();
    assert_eq!(probe, client::Probe::NotAgent);
}
