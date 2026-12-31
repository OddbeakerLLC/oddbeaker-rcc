//! Agent-as-library: run the RCC agent serve loop in-process, start/stop on
//! demand. This is the entry point the GUI app (`rcc-app`) hosts; the
//! `rcc-agent` binary is a thin shell over the same functions.
//!
//! Toggle semantics (operator decision, 2026-12-31): **disable closes active
//! sessions immediately** — `AgentHandle::stop()` shuts the listener down and
//! aborts every live connection. Each start/stop transition is recorded in the
//! audit log as `control_enabled` / `control_disabled` so the log shows when
//! control was switched off as well as what was done while it was on.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rcc_transport::server::{serve_with_hooks_until, ServeGuard, SessionHooks, TlsIdentity};

use crate::audit::AuditLog;
use crate::consent::SessionTracker;
use crate::rpc::Dispatcher;

/// Configuration for one agent instance.
pub struct AgentConfig {
    /// Address:port to bind (loopback by default; the GUI exposes an advanced
    /// setting for a LAN bind later).
    pub listen: SocketAddr,
    /// Optional REST surface (HTTPS, same token + cert): `GET /ping`,
    /// `GET /displays`, `POST /screenshot`, `POST /input`. `None` disables it.
    pub rest_listen: Option<SocketAddr>,
    /// Data directory for token + TLS identity + audit log.
    pub data_dir: PathBuf,
}

/// A running (or stopped) in-process agent. `stop()` is idempotent; dropping
/// the handle stops the agent.
pub struct AgentHandle {
    listen: SocketAddr,
    rest_listen: Option<SocketAddr>,
    data_dir: PathBuf,
    token: Arc<String>,
    fingerprint: String,
    tracker: Arc<SessionTracker>,
    audit: AuditLog,
    guard: Arc<ServeGuard>,
    server_thread: Option<std::thread::JoinHandle<()>>,
    indicator_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    stopped: bool,
}

/// Start the agent: bind `listen`, serve until stopped. Returns an error when
/// the data dir, token/TLS bootstrap, or bind fails.
pub fn start_agent(config: AgentConfig) -> Result<AgentHandle, String> {
    let dir = config.data_dir.clone();
    std::fs::create_dir_all(&dir).map_err(|e| format!("create data dir: {e}"))?;
    let token = Arc::new(
        rcc_transport::load_or_generate_token(&dir.join("token"))
            .map_err(|e| format!("load/generate token: {e}"))?,
    );
    let identity = TlsIdentity::load_or_generate(&dir)
        .map_err(|e| format!("load/generate TLS identity: {e}"))?;
    let fingerprint = identity.fingerprint();
    let audit = AuditLog::new(dir.join("audit.log"));
    let dispatcher = Arc::new(Dispatcher::new(Some(audit.clone())));

    // M3: consent indicator driven by authenticated-session count. On macOS
    // the indicator is an NSStatusItem driven on the main thread (AppKit is
    // main-thread-only) — the *binary* runs it in `main.rs`; the library
    // starts no indicator there (the GUI app's tray icon takes that role).
    let tracker = SessionTracker::new();
    // `mut` is only exercised on non-macOS (the assignment below is cfg'd out
    // there — macOS runs no indicator from the library).
    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut indicator_stop = None;
    #[cfg(not(target_os = "macos"))]
    {
        let indicator = crate::consent::platform_indicator();
        match &indicator {
            Some(_) => eprintln!("rcc-agent: consent indicator active"),
            None => eprintln!(
                "rcc-agent: WARNING: no consent indicator available on this platform/display; \
                 remote sessions will not be visibly indicated"
            ),
        }
        if let Some(indicator) = indicator {
            let tracker_for_loop = Arc::clone(&tracker);
            let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_for_loop = Arc::clone(&stop_flag);
            std::thread::Builder::new()
                .name("rcc-consent".to_string())
                .spawn(move || {
                    crate::consent::run_indicator_loop(tracker_for_loop, indicator, stop_for_loop);
                })
                .map_err(|e| format!("spawn consent indicator thread: {e}"))?;
            indicator_stop = Some(stop_flag);
        }
    }

    let guard = ServeGuard::new();
    let listen = config.listen;
    // Bind eagerly so a port conflict is reported to the caller (the GUI
    // toggle) instead of failing silently on the server thread.
    let std_listener =
        std::net::TcpListener::bind(listen).map_err(|e| format!("bind {listen}: {e}"))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|e| format!("bind {listen}: {e}"))?;
    // REST surface (optional): bind eagerly too, but a conflict here only
    // costs the REST endpoints — the WebSocket listener stays up.
    let rest_listener = match config.rest_listen {
        Some(rest_addr) => match std::net::TcpListener::bind(rest_addr) {
            Ok(l) => {
                if let Err(e) = l.set_nonblocking(true) {
                    return Err(format!("bind {rest_addr}: {e}"));
                }
                Some((l, rest_addr))
            }
            Err(e) => {
                eprintln!(
                    "rcc-agent: WARNING: REST listener bind {rest_addr} failed: {e} — \
                     continuing without the REST surface"
                );
                None
            }
        },
        None => None,
    };
    let token_for_serve = Arc::clone(&token);
    let tracker_for_hooks = Arc::clone(&tracker);
    let audit_path = audit.path().to_path_buf();
    let dir_for_serve = dir.clone();
    let fingerprint_for_serve = fingerprint.clone();
    let guard_for_serve = Arc::clone(&guard);
    let dispatcher_for_serve = Arc::clone(&dispatcher);
    let rest_for_serve = rest_listener;
    let server_thread = std::thread::Builder::new()
        .name("rcc-agent-server".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async move {
                let listener =
                    match tokio::net::TcpListener::from_std(std_listener) {
                        Ok(l) => l,
                        Err(e) => {
                            eprintln!("rcc-agent: listener setup failed: {e}");
                            return;
                        }
                    };
                eprintln!(
                    "rcc-agent {} listening on wss://{listen}/ (protocol {}); token at {}; audit log at {}; TLS cert fingerprint {}",
                    env!("CARGO_PKG_VERSION"),
                    rcc_core::PROTOCOL_VERSION,
                    dir_for_serve.join("token").display(),
                    audit_path.display(),
                    fingerprint_for_serve,
                );
                // REST surface: same token, same cert (one fingerprint for
                // both), same dispatcher (audit + consent) — served
                // concurrently with the WebSocket frame loop.
                if let Some((std_rest, rest_addr)) = rest_for_serve {
                    match tokio::net::TcpListener::from_std(std_rest) {
                        Ok(rest_listener) => match identity.tls_acceptor() {
                            Ok(acceptor) => {
                                let shutdown = guard_for_serve.subscribe();
                                tokio::spawn(crate::rest::serve_rest(
                                    rest_listener,
                                    acceptor,
                                    Arc::clone(&token_for_serve),
                                    (*dispatcher_for_serve).clone(),
                                    Arc::clone(&tracker_for_hooks),
                                    shutdown,
                                ));
                                eprintln!("rcc-agent: REST surface on https://{rest_addr}/ (GET /ping, GET /displays, POST /screenshot, POST /input)");
                            }
                            Err(e) => {
                                eprintln!("rcc-agent: WARNING: REST TLS setup failed: {e}");
                            }
                        },
                        Err(e) => {
                            eprintln!("rcc-agent: WARNING: REST listener setup failed: {e}");
                        }
                    }
                }
                let hooks = SessionHooks {
                    on_connect: {
                        let tracker = Arc::clone(&tracker_for_hooks);
                        Arc::new(move || tracker.session_started())
                    },
                    on_disconnect: {
                        let tracker = Arc::clone(&tracker_for_hooks);
                        Arc::new(move || tracker.session_ended())
                    },
                };
                if let Err(e) = serve_with_hooks_until(
                    listener,
                    &identity,
                    &token_for_serve,
                    move |req| {
                        let dispatcher = Arc::clone(&dispatcher);
                        async move { dispatcher.dispatch(req).await }
                    },
                    Some(hooks),
                    &guard_for_serve,
                )
                .await
                {
                    eprintln!("rcc-agent: server loop ended: {e}");
                }
            });
        })
        .map_err(|e| format!("spawn server thread: {e}"))?;

    audit.record_event(AuditLog::EVENT_CONTROL_ENABLED);

    Ok(AgentHandle {
        listen,
        rest_listen: config.rest_listen,
        data_dir: dir,
        token,
        fingerprint,
        tracker,
        audit,
        guard,
        server_thread: Some(server_thread),
        indicator_stop,
        stopped: false,
    })
}

impl AgentHandle {
    pub fn listen(&self) -> SocketAddr {
        self.listen
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The live pairing token (the GUI masks it for display).
    pub fn token(&self) -> &str {
        &self.token
    }

    /// SHA-256 fingerprint of the agent's TLS certificate (TOFU pin value).
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Session tracker (the macOS GUI drives its consent surface from it).
    pub fn tracker(&self) -> Arc<SessionTracker> {
        Arc::clone(&self.tracker)
    }

    /// Number of currently active authenticated sessions.
    pub fn session_count(&self) -> usize {
        self.tracker.count()
    }

    /// `false` once `stop()` has been called.
    pub fn is_running(&self) -> bool {
        !self.stopped
    }

    /// `wss://` URL for this agent; wildcard binds are replaced with the
    /// machine hostname so the URL is usable as-is (same rule as
    /// `rcc-agent handoff`).
    pub fn url(&self) -> String {
        let shown = match self.listen.to_string().split_once(':') {
            Some(("0.0.0.0", port)) | Some(("::", port)) => {
                format!("{}:{port}", local_hostname())
            }
            _ => self.listen.to_string(),
        };
        format!("wss://{shown}")
    }

    /// `https://` URL of the REST surface, when enabled (same hostname rule
    /// as `url()`; the same certificate serves both, so one fingerprint pins
    /// both surfaces).
    pub fn rest_url(&self) -> Option<String> {
        self.rest_listen.map(|addr| {
            let shown = match addr.to_string().split_once(':') {
                Some(("0.0.0.0", port)) | Some(("::", port)) => {
                    format!("{}:{port}", local_hostname())
                }
                _ => addr.to_string(),
            };
            format!("https://{shown}")
        })
    }

    /// Handoff bundle for the current token/URL/cert fingerprint (the GUI's
    /// "Export bundle" writes this 0600 via `rcc_transport::write_private`).
    pub fn handoff_bundle(&self) -> rcc_transport::HandoffBundle {
        let mut bundle = rcc_transport::HandoffBundle::new(
            self.url(),
            self.token.to_string(),
            self.fingerprint.clone(),
        );
        bundle.rest_url = self.rest_url();
        bundle
    }

    /// Stop the agent: no new connections, active sessions closed
    /// immediately, `control_disabled` recorded in the audit log. Idempotent.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.guard.shutdown();
        // Aborted connection tasks never run their on_disconnect hook; clear
        // the session count so consent indicators drop immediately.
        self.tracker.reset();
        self.audit.record_event(AuditLog::EVENT_CONTROL_DISABLED);
        if let Some(stop) = &self.indicator_stop {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(thread) = self.server_thread.take() {
            let _ = thread.join();
        }
    }

    /// Block until the agent is stopped (the daemon binary's run loop).
    pub fn wait(&mut self) {
        if let Some(thread) = self.server_thread.take() {
            let _ = thread.join();
        }
        self.stopped = true;
    }
}

impl Drop for AgentHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Mint a fresh pairing token and store it 0600 at `<dir>/token`. Callers
/// must restart the agent afterwards so the new token is the live one
/// (connected clients fail 401 on their next connect and must re-pair).
pub fn regenerate_token(dir: &Path) -> Result<String, String> {
    let token = rcc_transport::generate_token().map_err(|e| format!("generate token: {e}"))?;
    rcc_transport::write_private(&dir.join("token"), token.as_bytes())
        .map_err(|e| format!("write token: {e}"))?;
    Ok(token)
}

/// Best-effort local hostname for advertised URLs (wildcard binds only).
pub fn local_hostname() -> String {
    #[cfg(target_os = "windows")]
    {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".to_string())
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "localhost".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rcc-server-test-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Bind port 0 means the OS picks the port — but `AgentConfig.listen` is
    /// fixed before bind. Tests therefore use a reserved free port found by
    /// binding and releasing a listener.
    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn start_stop_records_toggle_events() {
        let dir = temp_dir("toggle");
        let port = free_port();
        let mut handle = start_agent(AgentConfig {
            listen: format!("127.0.0.1:{port}").parse().unwrap(),
            rest_listen: None,
            data_dir: dir.clone(),
        })
        .expect("start agent");
        assert!(handle.is_running());
        handle.stop();
        assert!(!handle.is_running());
        // Second stop is a no-op.
        handle.stop();

        let content = std::fs::read_to_string(dir.join("audit.log")).unwrap();
        let events: Vec<serde_json::Value> = content
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events.len(), 2, "one enable + one disable: {events:?}");
        assert_eq!(events[0]["method"], AuditLog::EVENT_CONTROL_ENABLED);
        assert_eq!(events[1]["method"], AuditLog::EVENT_CONTROL_DISABLED);
        assert_eq!(events[0]["ok"], true);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn url_and_bundle_shape() {
        let dir = temp_dir("url");
        let port = free_port();
        let mut handle = start_agent(AgentConfig {
            listen: format!("127.0.0.1:{port}").parse().unwrap(),
            rest_listen: None,
            data_dir: dir.clone(),
        })
        .expect("start agent");
        assert_eq!(handle.url(), format!("wss://127.0.0.1:{port}"));
        let bundle = handle.handoff_bundle();
        assert_eq!(bundle.url, handle.url());
        assert_eq!(bundle.token, handle.token());
        assert_eq!(bundle.cert_fingerprint, handle.fingerprint());
        assert!(!handle.token().is_empty());
        assert_eq!(handle.fingerprint().len(), 64, "sha-256 hex");
        handle.stop();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn regenerate_token_changes_the_stored_token() {
        let dir = temp_dir("regen");
        let first = rcc_transport::load_or_generate_token(&dir.join("token")).expect("first token");
        let second = regenerate_token(&dir).expect("regenerate");
        assert_ne!(first, second);
        let stored = std::fs::read_to_string(dir.join("token")).unwrap();
        assert_eq!(stored, second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("token"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bind_failure_is_an_error_not_a_panic() {
        // Occupy a port, then try to start an agent on it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = temp_dir("bindfail");
        let err = start_agent(AgentConfig {
            listen: format!("127.0.0.1:{port}").parse().unwrap(),
            rest_listen: None,
            data_dir: dir.clone(),
        })
        .err()
        .expect("bind conflict must be reported");
        assert!(err.contains("bind"), "{err}");
        // The occupied listener keeps the port busy for the whole test.
        drop(listener);
        std::fs::remove_dir_all(&dir).ok();
    }
}
