//! Server side: TLS listener + WebSocket upgrade with token auth + frame loop.

use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::Request as WsRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_hdr_async_with_config, WebSocketStream};

use rcc_core::{Request, Response};

use crate::{cert_fingerprint, ct_eq, write_private, TransportError};

/// Session lifecycle hooks fired by the server: `on_connect` after a
/// connection passes token auth (before any RPC), `on_disconnect` when that
/// connection ends (clean close, error, or drop). Auth failures fire neither.
#[derive(Clone)]
pub struct SessionHooks {
    pub on_connect: std::sync::Arc<dyn Fn() + Send + Sync>,
    pub on_disconnect: std::sync::Arc<dyn Fn() + Send + Sync>,
}

/// A self-signed TLS identity: DER cert + PKCS#8 DER key.
pub struct TlsIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl TlsIdentity {
    /// Load `cert.der`/`key.der` from `dir`, generating a new self-signed
    /// identity on first run (files written with `0600`).
    pub fn load_or_generate(dir: &Path) -> Result<Self, TransportError> {
        let cert_path = dir.join("cert.der");
        let key_path = dir.join("key.der");
        if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            return Ok(Self {
                cert_der: cert,
                key_der: key,
            });
        }
        let ck = rcgen::generate_simple_self_signed(vec![
            "localhost".to_string(),
            "rcc-agent".to_string(),
        ])
        .map_err(|e| TransportError::Tls(format!("cert generation: {e}")))?;
        let cert_der = ck.cert.der().as_ref().to_vec();
        let key_der = ck.key_pair.serialize_der();
        write_private(&cert_path, &cert_der)?;
        write_private(&key_path, &key_der)?;
        Ok(Self { cert_der, key_der })
    }

    /// SHA-256 fingerprint clients pin on first connect.
    pub fn fingerprint(&self) -> String {
        cert_fingerprint(&self.cert_der)
    }

    fn server_config(&self) -> Result<rustls::ServerConfig, TransportError> {
        let cert = CertificateDer::from(self.cert_der.clone());
        let key = PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
            self.key_der.clone(),
        ));
        // ring is deliberate for v1 (small, pure-Rust-friendly build); the
        // deprecation notice only flags missing post-quantum KX groups.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .expect("supported TLS versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .map_err(|e| TransportError::Tls(format!("server config: {e}")))
    }

    /// TLS acceptor for this identity. Secondary surfaces (the REST listener)
    /// reuse the same certificate so clients pin one fingerprint for both.
    pub fn tls_acceptor(&self) -> Result<TlsAcceptor, TransportError> {
        Ok(TlsAcceptor::from(Arc::new(self.server_config()?)))
    }
}

/// Serve forever on `listener`: TLS-accept each connection, require
/// `Authorization: Bearer <token>` on the WebSocket upgrade, then run the
/// JSON-RPC frame loop with `handler`.
pub async fn serve<F, Fut>(
    listener: TcpListener,
    identity: &TlsIdentity,
    token: &str,
    handler: F,
) -> Result<(), TransportError>
where
    F: Fn(Request) -> Fut + Send + Sync + 'static + Clone,
    Fut: Future<Output = Response> + Send + 'static,
{
    serve_with_hooks(listener, identity, token, handler, None).await
}

/// Like [`serve`], with optional session lifecycle hooks (consent tracking).
pub async fn serve_with_hooks<F, Fut>(
    listener: TcpListener,
    identity: &TlsIdentity,
    token: &str,
    handler: F,
    hooks: Option<SessionHooks>,
) -> Result<(), TransportError>
where
    F: Fn(Request) -> Fut + Send + Sync + 'static + Clone,
    Fut: Future<Output = Response> + Send + 'static,
{
    let guard = ServeGuard::new();
    serve_with_hooks_until(listener, identity, token, handler, hooks, &guard).await
}

/// Cooperative shutdown for the serve loop. `shutdown()` makes a
/// [`serve_with_hooks_until`] accept loop return **and aborts every active
/// connection task** (disable closes active sessions immediately). Aborted
/// connections die without running their `on_disconnect` hook — the caller
/// owns session-state cleanup (see `rcc_agent::server`).
pub struct ServeGuard {
    /// Authoritative stop flag: a shutdown that fires before any serve loop
    /// has subscribed to the wakeup channel must still be honored (a
    /// `watch::Sender` with zero receivers drops the send).
    flag: std::sync::atomic::AtomicBool,
    stop: tokio::sync::watch::Sender<bool>,
    conns: Mutex<Vec<tokio::task::AbortHandle>>,
}

impl ServeGuard {
    pub fn new() -> Arc<Self> {
        let (stop, _) = tokio::sync::watch::channel(false);
        Arc::new(Self {
            flag: std::sync::atomic::AtomicBool::new(false),
            stop,
            conns: Mutex::new(Vec::new()),
        })
    }

    /// Signal the serve loop to stop and close all active sessions. Idempotent.
    pub fn shutdown(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.stop.send(true);
    }

    /// Whether [`Self::shutdown`] has been called.
    pub fn is_stopped(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Watch receiver signalled on shutdown: secondary serve loops (the REST
    /// surface) select on it so they stop together with the WS listener.
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.stop.subscribe()
    }

    fn register(&self, handle: tokio::task::AbortHandle) {
        let mut conns = self.conns.lock().unwrap();
        conns.retain(|h| !h.is_finished());
        conns.push(handle);
    }

    fn abort_all(&self) {
        let conns = self.conns.lock().unwrap().drain(..).collect::<Vec<_>>();
        for h in conns {
            h.abort();
        }
    }
}

/// Like [`serve_with_hooks`], but returns when `guard.shutdown()` is called:
/// the listener stops accepting and every active connection task is aborted.
pub async fn serve_with_hooks_until<F, Fut>(
    listener: TcpListener,
    identity: &TlsIdentity,
    token: &str,
    handler: F,
    hooks: Option<SessionHooks>,
    guard: &ServeGuard,
) -> Result<(), TransportError>
where
    F: Fn(Request) -> Fut + Send + Sync + 'static + Clone,
    Fut: Future<Output = Response> + Send + 'static,
{
    let acceptor = TlsAcceptor::from(Arc::new(identity.server_config()?));
    let token = token.to_string();
    let mut shutdown = guard.stop.subscribe();
    loop {
        // A shutdown that raced ahead of this subscribe (fast stop after
        // start) must still be honored: the flag is authoritative, the watch
        // is only the wakeup.
        if guard.is_stopped() {
            break;
        }
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(x) => x,
                Err(_) => continue,
            },
            _ = shutdown.changed() => break,
        };
        let acceptor = acceptor.clone();
        let token = token.clone();
        let handler = handler.clone();
        let hooks = hooks.clone();
        let handle = tokio::spawn(async move {
            if let Err(e) = handle_connection(acceptor, token, handler, hooks, stream).await {
                if is_plaintext_probe(&e) {
                    // Plaintext client (http:// probe, port scanner) on the
                    // TLS port: dies inside the TLS accept before any auth or
                    // RPC, so it is harmless — debug-level noise only.
                    if cfg!(debug_assertions) {
                        eprintln!("rcc-agent: non-TLS client on TLS port from {peer}");
                    }
                } else {
                    eprintln!("rcc-agent: connection ended ({peer}): {e}");
                }
            }
        });
        guard.register(handle.abort_handle());
    }
    // Disable closes active sessions: abort every live connection task. The
    // sockets drop with the tasks, so clients see the connection close.
    guard.abort_all();
    Ok(())
}

/// True when a connection error is the signature of a plaintext client
/// (http:// probe, `ws://` client, port/health scanner) hitting the TLS port:
/// rustls rejects the first received bytes as an invalid TLS record. Such a
/// connection dies inside the TLS accept — before token auth or any RPC — so
/// it is harmless and only worth debug-level logging.
pub fn is_plaintext_probe(err: &TransportError) -> bool {
    match err {
        TransportError::Io(e) => {
            let msg = e.to_string();
            msg.contains("corrupt message")
                || msg.contains("InvalidContentType")
                || msg.contains("not a valid TLS record")
        }
        _ => false,
    }
}

async fn handle_connection<F, Fut>(
    acceptor: TlsAcceptor,
    token: String,
    handler: F,
    hooks: Option<SessionHooks>,
    stream: TcpStream,
) -> Result<(), TransportError>
where
    F: Fn(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    let tls_stream = acceptor.accept(stream).await?;
    // Auth happens inside the upgrade callback: a wrong/missing token is
    // rejected with HTTP 401 before any RPC can be sent.
    let expected = token;
    let check = move |req: &WsRequest, resp: http::Response<()>| {
        let ok = req
            .headers()
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|presented| ct_eq(presented.as_bytes(), expected.as_bytes()))
            .unwrap_or(false);
        if ok {
            Ok(resp)
        } else {
            Err(http::Response::builder()
                .status(http::StatusCode::UNAUTHORIZED)
                .body(None)
                .unwrap())
        }
    };
    let ws: WebSocketStream<_> = accept_hdr_async_with_config(tls_stream, check, None).await?;
    // Auth passed: a remote session is now active.
    if let Some(hooks) = &hooks {
        (hooks.on_connect)();
    }
    let result = run_frames(ws, handler).await;
    if let Some(hooks) = &hooks {
        (hooks.on_disconnect)();
    }
    result
}

async fn run_frames<S, F, Fut>(ws: WebSocketStream<S>, handler: F) -> Result<(), TransportError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: Fn(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    let (mut sink, mut source) = ws.split();
    while let Some(msg) = source.next().await {
        match msg? {
            Message::Text(text) => {
                let response = match serde_json::from_str::<Request>(&text) {
                    Ok(req) => handler(req).await,
                    Err(e) => Response::err(
                        0,
                        rcc_core::codes::PARSE_ERROR,
                        &format!("unparseable request: {e}"),
                    ),
                };
                let wire = serde_json::to_string(&response)
                    .map_err(|e| TransportError::Protocol(format!("serialize: {e}")))?;
                sink.send(Message::Text(wire)).await?;
            }
            Message::Close(_) => break,
            Message::Ping(p) => sink.send(Message::Pong(p)).await?,
            // Binary frames are not part of the protocol; ignore them.
            _ => {}
        }
    }
    Ok(())
}
