//! Server-side TLS identity + cooperative shutdown for the agent's serve
//! loops.
//!
//! The MVP serves **HTTPS REST only** (operator decision 2027-01-01: the
//! WebSocket transport is removed entirely). This module keeps the pieces
//! every surface shares: the self-signed [`TlsIdentity`] (one certificate
//! pins the whole agent) and the [`ServeGuard`] shutdown coordinator
//! (disable closes active sessions immediately).

use std::path::Path;
use std::sync::{Arc, Mutex};

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

use crate::{cert_fingerprint, write_private, TransportError};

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

    /// TLS acceptor for this identity.
    pub fn tls_acceptor(&self) -> Result<TlsAcceptor, TransportError> {
        Ok(TlsAcceptor::from(Arc::new(self.server_config()?)))
    }
}

/// Cooperative shutdown for a serve loop. `shutdown()` makes the accept loop
/// return **and aborts every active connection task** (disable closes active
/// sessions immediately). Aborted connections die without running their
/// cleanup hooks — the caller owns session-state cleanup (see
/// `rcc_agent::server`).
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

    /// Watch receiver signalled on shutdown: secondary serve loops select on
    /// it so they stop together with the primary listener.
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.stop.subscribe()
    }

    /// Register a connection task so `shutdown()` can abort it.
    pub fn register(&self, handle: tokio::task::AbortHandle) {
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

    /// Abort every registered connection task (called by the serve loop when
    /// the guard fires).
    pub fn abort_connections(&self) {
        self.abort_all();
    }
}

/// True when a connection error is the signature of a plaintext client
/// (http:// probe, port scanner) hitting the TLS port: rustls rejects the
/// first received bytes as an invalid TLS record. Such a connection dies
/// inside the TLS accept — before token auth or any RPC — so it is harmless
/// and only worth debug-level logging.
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
