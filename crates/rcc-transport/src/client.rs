//! Client side: TLS with TOFU cert pinning + authenticated REST calls.
//!
//! The MVP speaks plain HTTPS request/response (one request per connection,
//! `Connection: close`): `GET /ping`, `GET /displays`, `POST /screenshot`,
//! `POST /input` — the four-endpoint REST surface (docs/MVP-SPEC.md §4). The
//! pairing token rides on every request as `Authorization: Bearer <token>`.
//!
//! TLS: the agent serves a self-signed certificate; the client pins its
//! SHA-256 fingerprint on first connect (TOFU) and refuses to talk to any
//! other certificate afterwards — the pin is checked before the token is
//! ever sent.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio::io::AsyncWriteExt;
use tokio_rustls::TlsConnector;

use rcc_core::{methods, Response};

use crate::{cert_fingerprint, PinStore, TransportError};

/// Shared state through which the TOFU verifier reports a newly-learned
/// certificate fingerprint to the caller after a successful connect.
#[derive(Default, Debug)]
struct LearnedPin(Mutex<Option<String>>);

/// Verifier that enforces a pinned SHA-256 cert fingerprint; when nothing is
/// pinned yet it accepts the first certificate seen (Trust On First Use) and
/// records it in `learned` for the caller to persist. Also used by
/// `probe_agent` (discovery happens before any pin exists).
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

/// Build a TLS client config around a TOFU verifier for `pinned`.
fn client_config(
    pinned: Option<String>,
    learned: Arc<LearnedPin>,
) -> Result<rustls::ClientConfig, TransportError> {
    // ring is deliberate for v1 (small, pure-Rust-friendly build); the
    // deprecation notice only flags missing post-quantum KX groups.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = TofuVerifier {
        pinned,
        learned,
        provider: provider.clone(),
    };
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .expect("supported TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}

/// Parse an `https://host:port` URL (a `wss://` prefix is accepted for
/// backward compatibility with pre-MVP profiles and bundles — same authority
/// form). Returns the `host:port` authority.
pub fn authority_of(url: &str) -> Result<String, TransportError> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("wss://"))
        .ok_or_else(|| TransportError::Config("url must start with https:// (or wss://)".into()))?;
    let host = rest.split('/').next().unwrap_or(rest);
    if host.is_empty() {
        return Err(TransportError::Config("url has no host".into()));
    }
    Ok(host.to_string())
}

/// `ServerName` for the TLS handshake from a `host:port` authority (IP
/// literals and DNS names both work; the certificate is pinned by fingerprint,
/// so the name is never verified against the cert — it only needs to parse).
fn server_name(authority: &str) -> Result<ServerName<'static>, TransportError> {
    // Strip the port: bracketed IPv6 first, then the last `:` separator.
    let host = if let Some(rest) = authority.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => &rest[..end],
            None => authority,
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, _)) if !h.is_empty() => h,
            _ => authority,
        }
    };
    ServerName::try_from(host.to_string())
        .map_err(|e| TransportError::Config(format!("bad host {host:?}: {e}")))
}

/// Result of probing one `https://host:port` endpoint during setup discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// An rcc-agent answered: it rejected the unauthenticated `GET /ping`
    /// with the protocol's 401, and we record the certificate fingerprint it
    /// presented.
    Agent { fingerprint: String },
    /// Reachable but not an rcc-agent (or unreachable/TLS failure/timeout).
    NotAgent,
}

/// Probe one endpoint for a live rcc-agent: complete a TLS handshake (any
/// certificate accepted; fingerprint recorded), then send an unauthenticated
/// `GET /ping`. An rcc-agent answers HTTP 401 before any processing (the auth
/// check runs on every request), which no other TLS service will produce for
/// this exact request — that 401 is the identification.
pub async fn probe_agent(url: &str, timeout: std::time::Duration) -> Result<Probe, TransportError> {
    let host = authority_of(url)?;
    let learned = Arc::new(LearnedPin::default());
    let config = client_config(None, Arc::clone(&learned))?;
    let connector = TlsConnector::from(Arc::new(config));
    let outcome = tokio::time::timeout(timeout, async {
        let stream = tokio::net::TcpStream::connect(&host).await?;
        let mut tls = connector.connect(server_name(&host)?, stream).await?;
        let request = format!("GET /ping HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        tls.write_all(request.as_bytes()).await?;
        tls.flush().await?;
        let mut buf = Vec::new();
        read_to_eof(&mut tls, &mut buf).await;
        Ok::<Vec<u8>, TransportError>(buf)
    })
    .await;
    let fingerprint = learned.0.lock().unwrap().clone().unwrap_or_default();
    match outcome {
        Ok(Ok(bytes)) => {
            let status = parse_status(&bytes).unwrap_or(0);
            if status == 401 {
                Ok(Probe::Agent { fingerprint })
            } else {
                Ok(Probe::NotAgent)
            }
        }
        // Refused, timeout, TLS failure, plain-HTTP-on-TLS-port…
        _ => Ok(Probe::NotAgent),
    }
}

/// Read until EOF, tolerating a peer that skips TLS `close_notify` (rustls
/// surfaces that as `UnexpectedEof`); whatever arrived is kept.
async fn read_to_eof<S>(tls: &mut S, buf: &mut Vec<u8>)
where
    S: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut chunk = [0u8; 8192];
    loop {
        match tls.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => break,
        }
    }
}

/// First line's HTTP status code, if the bytes look like an HTTP response.
fn parse_status(bytes: &[u8]) -> Option<u16> {
    let head_end = bytes.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&bytes[..head_end]).ok()?;
    let status_word = head.split_whitespace().nth(1)?;
    status_word.parse().ok()
}

/// Outcome of a connect: the live connection plus pin information.
pub struct ConnectOutcome {
    pub connection: Connection,
    /// `Some(fp)` when this was a first connect and `fp` should be pinned
    /// (persisted) by the caller.
    pub newly_pinned: Option<String>,
}

/// An authenticated REST client for one rcc-agent. Every [`Connection::call`]
/// is one independent HTTPS request (the agent serves one request per
/// connection); the TLS certificate is pinned for the lifetime of the
/// connection object.
pub struct Connection {
    host: String,
    token: String,
    connector: TlsConnector,
    next_id: i64,
}

/// Connect to `url` (https://host:port) with `token`, enforcing the pin for
/// `host_key` (typically `host:port`) from `pin_store`. On first connect the
/// server certificate is accepted and its fingerprint returned in
/// `newly_pinned` for the caller to persist. The TLS handshake runs here so a
/// pin mismatch is refused before any call is made.
pub async fn connect(
    url: &str,
    token: &str,
    host_key: &str,
    pin_store: &PinStore,
    pin_store_path: &Path,
) -> Result<ConnectOutcome, TransportError> {
    let host = authority_of(url)?;
    let pinned = pin_store.get(host_key).map(str::to_string);
    let learned = Arc::new(LearnedPin::default());
    let config = client_config(pinned.clone(), Arc::clone(&learned))?;
    let connector = TlsConnector::from(Arc::new(config));

    // TOFU handshake up front: a wrong pin dies here, before any token is sent.
    let stream = tokio::net::TcpStream::connect(&host).await?;
    connector.connect(server_name(&host)?, stream).await?;

    let newly_pinned = learned.0.lock().unwrap().take();
    if let Some(fp) = &newly_pinned {
        let mut updated = pin_store.clone();
        updated.set(host_key, fp);
        updated.save(pin_store_path)?;
    }
    // Rebuild the connector with the learned pin so every later call enforces it.
    let config = client_config(
        pinned.or(newly_pinned.clone()),
        Arc::new(LearnedPin::default()),
    )?;
    let connector = TlsConnector::from(Arc::new(config));
    Ok(ConnectOutcome {
        connection: Connection {
            host,
            token: token.to_string(),
            connector,
            next_id: 0,
        },
        newly_pinned,
    })
}

/// The seven input methods `POST /input` accepts (ping/displays are GETs;
/// screenshot has its own endpoint).
const INPUT_METHODS: [&str; 7] = [
    methods::MOUSE_MOVE,
    methods::MOUSE_CLICK,
    methods::MOUSE_DOUBLE_CLICK,
    methods::MOUSE_DRAG,
    methods::SCROLL,
    methods::KEY,
    methods::TYPE_TEXT,
];

impl Connection {
    /// Perform one RPC: routed to the matching REST endpoint (ping/displays
    /// are GETs, screenshot posts its params, the seven input methods post to
    /// `/input`). One HTTPS request per call.
    pub async fn call(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<Response, TransportError> {
        self.next_id += 1;
        let id = self.next_id;
        let (http_method, path, body) = match method {
            methods::PING => ("GET", "/ping", None),
            methods::LIST_DISPLAYS => ("GET", "/displays", None),
            methods::SCREENSHOT => (
                "POST",
                "/screenshot",
                Some(params.unwrap_or_else(|| serde_json::json!({})).to_string()),
            ),
            m if INPUT_METHODS.contains(&m) => (
                "POST",
                "/input",
                Some(
                    serde_json::json!({ "method": m, "params": params.unwrap_or_else(|| serde_json::json!({})) })
                        .to_string(),
                ),
            ),
            other => {
                return Err(TransportError::Protocol(format!(
                    "method {other:?} has no REST endpoint (available: ping, list_displays, screenshot, the seven input methods)"
                )))
            }
        };
        let (status, body_bytes) = self.request(http_method, path, body.as_deref()).await?;
        if status == 200 {
            let result: serde_json::Value = if body_bytes.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_slice(&body_bytes)
                    .map_err(|e| TransportError::Protocol(format!("unparseable response: {e}")))?
            };
            return Ok(Response::ok(id, result));
        }
        // Error: the body is {"error":{"code":<json-rpc code>,"message":"…"}}.
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_bytes) {
            if let Some(err) = value.get("error") {
                let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32603) as i32;
                let message = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("request failed")
                    .to_string();
                return Ok(Response::err(id, code, &message));
            }
        }
        Err(TransportError::Protocol(format!(
            "unexpected HTTP {status} from agent"
        )))
    }

    /// Kept for API compatibility with the pre-MVP session client: REST has
    /// no long-lived connection to close (one request per connection).
    pub async fn close(&mut self) {}

    /// One HTTPS request: TCP connect + TLS + request head/body + response.
    /// Returns (status, body bytes).
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, Vec<u8>), TransportError> {
        let stream = tokio::net::TcpStream::connect(&self.host).await?;
        let mut tls = self
            .connector
            .connect(server_name(&self.host)?, stream)
            .await?;
        let body = body.unwrap_or("");
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.host,
            self.token,
            body.len(),
        );
        tls.write_all(head.as_bytes()).await?;
        if !body.is_empty() {
            tls.write_all(body.as_bytes()).await?;
        }
        tls.flush().await?;
        let mut buf = Vec::new();
        read_to_eof(&mut tls, &mut buf).await;
        let head_end = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| TransportError::Protocol("bad HTTP response: no header end".into()))?;
        let head = std::str::from_utf8(&buf[..head_end])
            .map_err(|_| TransportError::Protocol("bad HTTP response head".into()))?;
        let status = parse_status(&buf)
            .ok_or_else(|| TransportError::Protocol("bad HTTP status line".into()))?;
        let mut body = buf[head_end + 4..].to_vec();
        // Honor Content-Length when present (the agent always sends it).
        if let Some(len) = head
            .lines()
            .filter_map(|l| {
                let (name, value) = l.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .next()
        {
            body.truncate(len);
        }
        Ok((status, body))
    }
}
