//! Agent-as-library integration test (no X server needed): start_agent serves
//! real clients, stop() closes active sessions immediately, toggle transitions
//! land in the audit log, and the agent restarts cleanly on the same data dir.

use std::time::Duration;

use rcc_agent::server::{regenerate_token, start_agent, AgentConfig};
use rcc_transport::client::{connect, Connection};
use rcc_transport::PinStore;

pub mod tempdir {
    use std::path::PathBuf;
    use std::process;

    pub struct TempDir {
        pub path: PathBuf,
    }

    impl TempDir {
        pub fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("rcc-serverlib-{}-{}", process::id(), nanos()));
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

    fn nanos() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }
}

/// Reserve a free port by binding and releasing a listener (the OS does not
/// hand the same port out again immediately in practice; a retry loop below
/// absorbs any race).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn connect_with_retry(url: &str, token: &str, pins: &tempdir::TempDir) -> Connection {
    let pin_store = PinStore::load(&pins.path.join("known_hosts.json"));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match connect(
            url,
            token,
            url,
            &pin_store,
            &pins.path.join("known_hosts.json"),
        )
        .await
        {
            Ok(outcome) => return outcome.connection,
            Err(_) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("connect to {url}: {e}"),
        }
    }
}

#[tokio::test]
async fn start_serve_stop_restart_lifecycle() {
    let dir = tempdir::TempDir::new();
    let pins = tempdir::TempDir::new();
    let port = free_port();
    let url = format!("wss://127.0.0.1:{port}");

    let mut handle = start_agent(AgentConfig {
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        rest_listen: None,
        data_dir: dir.path.clone(),
    })
    .expect("start agent");

    // Real client round trip through the in-process agent.
    let mut conn = connect_with_retry(&url, handle.token(), &pins).await;
    let resp = conn.call("ping", None).await.expect("ping");
    assert!(resp.error.is_none(), "ping error: {:?}", resp.error);

    // The authenticated connection registers as an active session.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while handle.session_count() == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(handle.session_count(), 1, "session tracked while connected");

    // Disable closes active sessions: the open connection dies and the
    // tracker clears.
    handle.stop();
    let call = tokio::time::timeout(Duration::from_secs(3), conn.call("ping", None)).await;
    assert!(
        matches!(call, Err(_) | Ok(Err(_))),
        "connection must be closed by stop(): {call:?}"
    );
    assert_eq!(handle.session_count(), 0, "sessions cleared on stop");

    // New connections are refused while stopped.
    let refused = connect(
        &url,
        handle.token(),
        &url,
        &PinStore::load(&pins.path.join("known_hosts.json")),
        &pins.path.join("known_hosts.json"),
    )
    .await;
    assert!(refused.is_err(), "stopped agent must refuse connections");

    // Audit log: control_enabled first, control_disabled last.
    let audit = std::fs::read_to_string(dir.path.join("audit.log")).unwrap();
    let events: Vec<serde_json::Value> = audit
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.first().unwrap()["method"], "control_enabled");
    assert_eq!(events.last().unwrap()["method"], "control_disabled");

    // Restart on the same data dir + port: same token still pairs.
    let mut handle2 = start_agent(AgentConfig {
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        rest_listen: None,
        data_dir: dir.path.clone(),
    })
    .expect("restart agent");
    assert_eq!(handle2.token(), handle.token(), "token persists");
    let mut conn2 = connect_with_retry(&url, handle2.token(), &pins).await;
    let resp = conn2.call("ping", None).await.expect("ping after restart");
    assert!(resp.error.is_none());
    handle2.stop();
}

#[tokio::test]
async fn regenerated_token_replaces_the_live_one() {
    let dir = tempdir::TempDir::new();
    let pins = tempdir::TempDir::new();
    let port = free_port();
    let url = format!("wss://127.0.0.1:{port}");

    let mut handle = start_agent(AgentConfig {
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        rest_listen: None,
        data_dir: dir.path.clone(),
    })
    .expect("start agent");
    let old_token = handle.token().to_string();

    // Rotation flow: stop, mint a new token, start again — old clients fail
    // 401 on their next connect, the new token pairs.
    handle.stop();
    let new_token = regenerate_token(&dir.path).expect("regenerate");
    assert_ne!(old_token, new_token);
    let mut handle2 = start_agent(AgentConfig {
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        rest_listen: None,
        data_dir: dir.path.clone(),
    })
    .expect("restart with new token");
    assert_eq!(handle2.token(), new_token);

    let mut conn = connect_with_retry(&url, &new_token, &pins).await;
    let resp = conn.call("ping", None).await.expect("ping with new token");
    assert!(resp.error.is_none());

    let rejected = connect(
        &url,
        &old_token,
        &url,
        &PinStore::load(&pins.path.join("known_hosts.json")),
        &pins.path.join("known_hosts.json"),
    )
    .await;
    assert!(
        rejected.is_err(),
        "old token must be rejected after rotation"
    );
    handle2.stop();
}

#[tokio::test]
async fn stop_without_clients_returns() {
    let dir = tempdir::TempDir::new();
    let port = free_port();
    let mut handle = start_agent(AgentConfig {
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        rest_listen: None,
        data_dir: dir.path.clone(),
    })
    .expect("start agent");
    eprintln!("started; stopping now");
    handle.stop();
    eprintln!("stopped ok");
}
