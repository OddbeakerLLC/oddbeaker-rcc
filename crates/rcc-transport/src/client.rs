//! Client side: TLS connect with TOFU cert pinning + authenticated request/response.

use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{
    connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream,
};

use rcc_core::{Request, Response};

use crate::{cert_fingerprint, PinStore, TransportError};

/// Shared state through which the TOFU verifier reports a newly-learned
/// certificate fingerprint to the caller after a successful connect.
#[derive(Default, Debug)]
struct LearnedPin(Mutex<Option<String>>);

/// Verifier that enforces a pinned SHA-256 cert fingerprint; when nothing is
/// pinned yet it accepts the first certificate seen (Trust On First Use) and
/// records it in `learned` for the caller to persist.
struct TofuVerifier {
    pinned: Option<String>,
    learned: Arc<LearnedPin>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl std::fmt::Debug for TofuVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TofuVerifier")
            .field("pinned", &self.pinned)
            .finish_non_exhaustive()
    }
}

impl TofuVerifier {
    fn fingerprint_of(end_entity: &CertificateDer<'_>) -> String {
        cert_fingerprint(end_entity.as_ref())
    }
}

impl ServerCertVerifier for TofuVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = Self::fingerprint_of(end_entity);
        match &self.pinned {
            None => {
                *self.learned.0.lock().unwrap() = Some(fp);
                Ok(ServerCertVerified::assertion())
            }
            Some(pinned) if *pinned == fp => Ok(ServerCertVerified::assertion()),
            Some(pinned) => Err(rustls::Error::General(format!(
                "certificate fingerprint mismatch: pinned {pinned}, server presented {fp} — \
                 if the agent was reinstalled, delete the pinned entry in known_hosts.json"
            ))),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// An authenticated connection to an rcc-agent.
pub struct Connection {
    ws: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    next_id: i64,
}

/// Result of probing one `wss://host:port` endpoint during setup discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// An rcc-agent answered: it rejected the unauthenticated upgrade with the
    /// protocol's 401, and we record the certificate fingerprint it presented.
    Agent { fingerprint: String },
    /// Reachable but not an rcc-agent (or unreachable/TLS failure/timeout).
    NotAgent,
}

/// Verifier used only by `probe_agent`: accepts any certificate (discovery
/// happens before TOFU pinning exists) and records the end-entity fingerprint.
#[derive(Debug)]
struct ProbeVerifier {
    learned: Arc<Mutex<Option<String>>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for ProbeVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        *self.learned.lock().unwrap() = Some(cert_fingerprint(end_entity.as_ref()));
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Probe one endpoint for a live rcc-agent: complete a TLS handshake (any
/// certificate accepted; fingerprint recorded), then attempt a WebSocket
/// upgrade **without** a token. An rcc-agent answers HTTP 401 before any RPC
/// (the auth check lives in the upgrade callback), which no other TLS service
/// will produce for this exact request — that 401 is the identification.
pub async fn probe_agent(url: &str, timeout: std::time::Duration) -> Result<Probe, TransportError> {
    let learned = Arc::new(Mutex::new(None));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = ProbeVerifier {
        learned: Arc::clone(&learned),
        provider: Arc::clone(&provider),
    };
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .expect("supported TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let connector = Connector::Rustls(Arc::new(config));

    let request = url
        .into_client_request()
        .map_err(|e| TransportError::Config(format!("bad probe url: {e}")))?;

    let outcome = tokio::time::timeout(
        timeout,
        connect_async_tls_with_config(request, None, false, Some(connector)),
    )
    .await;
    match outcome {
        Ok(Ok((_ws, _resp))) => {
            // Authenticated upgrade succeeded — it IS an agent (probe carries
            // no token, so this should not happen; treat as agent anyway).
            let fp = learned.lock().unwrap().clone().unwrap_or_default();
            Ok(Probe::Agent { fingerprint: fp })
        }
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
            if resp.status().as_u16() == 401 =>
        {
            let fp = learned.lock().unwrap().clone().unwrap_or_default();
            Ok(Probe::Agent { fingerprint: fp })
        }
        // Refused, timeout, TLS failure, non-401 HTTP, plain-HTTP-on-TLS-port…
        _ => Ok(Probe::NotAgent),
    }
}

/// Outcome of a connect: the live connection plus pin information.
pub struct ConnectOutcome {
    pub connection: Connection,
    /// `Some(fp)` when this was a first connect and `fp` should be pinned
    /// (persisted) by the caller.
    pub newly_pinned: Option<String>,
}

/// Connect to `url` (wss://host:port) with `token`, enforcing the pin for
/// `host_key` (typically `host:port`) from `pin_store`. On first connect the
/// server certificate is accepted and its fingerprint returned in
/// `newly_pinned` for the caller to persist.
pub async fn connect(
    url: &str,
    token: &str,
    host_key: &str,
    pin_store: &PinStore,
    pin_store_path: &Path,
) -> Result<ConnectOutcome, TransportError> {
    let pinned = pin_store.get(host_key).map(str::to_string);
    let learned = Arc::new(LearnedPin::default());
    // ring is deliberate for v1 (small, pure-Rust-friendly build); the
    // deprecation notice only flags missing post-quantum KX groups.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = TofuVerifier {
        pinned: pinned.clone(),
        learned: learned.clone(),
        provider: provider.clone(),
    };
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .expect("supported TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let connector = Connector::Rustls(Arc::new(config));

    let mut request = url.into_client_request()?;
    request.headers_mut().insert(
        http::header::AUTHORIZATION,
        http::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|e| TransportError::Config(format!("token header: {e}")))?,
    );

    let (ws, _resp) = connect_async_tls_with_config(request, None, false, Some(connector))
        .await
        .map_err(|e| match e {
            tokio_tungstenite::tungstenite::Error::Http(resp) if resp.status().as_u16() == 401 => {
                TransportError::Auth("rejected: bad or missing pairing token".into())
            }
            other => TransportError::Ws(other),
        })?;

    let newly_pinned = learned.0.lock().unwrap().take();
    if let Some(fp) = &newly_pinned {
        let mut updated = pin_store.clone();
        updated.set(host_key, fp);
        updated.save(pin_store_path)?;
    }
    Ok(ConnectOutcome {
        connection: Connection { ws, next_id: 0 },
        newly_pinned,
    })
}

impl Connection {
    /// Send one JSON-RPC request and await its response (v1 is strictly
    /// request/response; no pipelining).
    pub async fn call(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<Response, TransportError> {
        self.next_id += 1;
        let id = self.next_id;
        let req = Request::new(id, method, params);
        let wire = serde_json::to_string(&req)
            .map_err(|e| TransportError::Protocol(format!("serialize: {e}")))?;
        self.ws.send(Message::Text(wire)).await?;
        loop {
            let msg = self
                .ws
                .next()
                .await
                .ok_or_else(|| TransportError::Protocol("connection closed".into()))??;
            match msg {
                Message::Text(text) => {
                    let resp: Response = serde_json::from_str(&text).map_err(|e| {
                        TransportError::Protocol(format!("unparseable response: {e}"))
                    })?;
                    if resp.id != id {
                        // Not ours (no server-initiated messages in v1); skip.
                        continue;
                    }
                    return Ok(resp);
                }
                Message::Close(_) => {
                    return Err(TransportError::Protocol(
                        "connection closed by agent".into(),
                    ))
                }
                Message::Ping(p) => self.ws.send(Message::Pong(p)).await?,
                _ => {}
            }
        }
    }

    /// Send a WebSocket close frame so the agent's log stays clean.
    pub async fn close(&mut self) {
        let _ = self.ws.send(Message::Close(None)).await;
        let _ = self.ws.flush().await;
    }
}
