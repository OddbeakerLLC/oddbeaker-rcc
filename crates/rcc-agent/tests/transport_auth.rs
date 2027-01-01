//! REST transport + auth integration test (no X server needed): correct token
//! is accepted, wrong token is rejected with 401/AUTH_FAILED on every request,
//! unknown methods are refused, TOFU pinning works, and the discovery probe
//! identifies an rcc-agent by its unauthenticated-ping 401.

use std::time::Duration;

use rcc_agent::rest::serve_rest;
use rcc_core::codes;
use rcc_transport::client::{self, connect, Connection};
use rcc_transport::server::{ServeGuard, TlsIdentity};
use rcc_transport::PinStore;

use rcc_agent::consent::SessionTracker;
use rcc_agent::rpc::Dispatcher;

async fn spawn_agent() -> (u16, String, tempdir::TempDir) {
    let dir = tempdir::TempDir::new();
    let identity = TlsIdentity::load_or_generate(&dir.path).unwrap();
    let token = rcc_transport::load_or_generate_token(&dir.path.join("token")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token_for_serve = std::sync::Arc::new(token.clone());
    let guard = ServeGuard::new();
    tokio::spawn(async move {
        let _ = serve_rest(
            listener,
            identity.tls_acceptor().unwrap(),
            token_for_serve,
            Dispatcher::new(None),
            SessionTracker::new(),
            guard,
        )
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

async fn connect_with_token(port: u16, token: &str) -> Result<Connection, String> {
    let dir = tempdir::TempDir::new();
    let store = PinStore::default();
    let url = format!("https://127.0.0.1:{port}");
    let outcome = connect(
        &url,
        token,
        "test-host",
        &store,
        &dir.path.join("pins.json"),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(outcome.connection)
}

#[tokio::test]
async fn correct_token_is_accepted() {
    let (port, token, dir) = spawn_agent().await;
    let mut conn = connect_with_token(port, &token).await.unwrap();
    let resp = conn
        .call("ping", None)
        .await
        .map_err(|e| e.to_string())
        .unwrap();
    assert!(resp.error.is_none());
    assert_eq!(resp.result.unwrap()["agent"], "rcc-agent");
    drop(dir);
}

#[tokio::test]
async fn wrong_token_is_rejected_with_auth_failed_on_every_request() {
    let (port, _token, _dir) = spawn_agent().await;
    let mut conn = connect_with_token(port, "wrong-token").await.unwrap();
    // REST auth is per-request: the TLS handshake succeeds, the request
    // itself is rejected 401 before any processing.
    for _ in 0..2 {
        let resp = conn.call("ping", None).await.unwrap();
        let err = resp.error.expect("wrong token must be rejected");
        assert_eq!(err.code, codes::AUTH_FAILED, "{err:?}");
    }
}

#[tokio::test]
async fn unknown_method_is_refused_client_side() {
    let (port, token, _dir) = spawn_agent().await;
    let mut conn = connect_with_token(port, &token).await.unwrap();
    // The REST surface has four endpoints; a method with no endpoint is
    // refused before anything is sent.
    let err = conn
        .call("bogus_method", None)
        .await
        .expect_err("unknown method must not round-trip");
    assert!(
        err.to_string().contains("no REST endpoint"),
        "unexpected: {err}"
    );
}

#[tokio::test]
async fn pin_mismatch_is_refused_on_second_connect() {
    let (port, token, _dir) = spawn_agent().await;
    let dir = tempdir::TempDir::new();
    let pins = dir.path.join("pins.json");
    // First connect learns the pin.
    let outcome = connect(
        &format!("https://127.0.0.1:{port}"),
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
    let outcome2 = connect(
        &format!("https://127.0.0.1:{port}"),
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
    let outcome = connect(
        &format!("https://127.0.0.1:{port}"),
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
    let mut conn = connect_with_token(port, &token).await.unwrap();
    let resp = conn.call("ping", None).await.unwrap();
    assert!(resp.error.is_none());
}

#[tokio::test]
async fn probe_identifies_agent_and_reports_fingerprint() {
    let (port, _token, dir) = spawn_agent().await;
    let identity = TlsIdentity::load_or_generate(&dir.path).unwrap();
    let probe = client::probe_agent(&format!("https://127.0.0.1:{port}"), Duration::from_secs(3))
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
    let probe = client::probe_agent(&format!("https://127.0.0.1:{port}"), Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(probe, client::Probe::NotAgent);

    // A closed port (nothing listening).
    let probe = client::probe_agent("https://127.0.0.1:1", Duration::from_millis(400))
        .await
        .unwrap();
    assert_eq!(probe, client::Probe::NotAgent);
}
