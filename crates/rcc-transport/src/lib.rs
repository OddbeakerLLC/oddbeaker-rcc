//! rcc-transport — TLS + token-auth plumbing shared by rcc-agent (server side)
//! and REST/MCP clients (controller side).
//!
//! The MVP wire surface is **HTTPS REST** (one request per connection; see
//! protocol/PROTOCOL.md): the pairing token is presented as an
//! `Authorization: Bearer <token>` header on every request and is checked
//! (constant-time) before anything is processed — no RPC is ever performed
//! for an unauthenticated caller.
//!
//! TLS: the agent generates a self-signed certificate on first run and serves
//! TLS 1.2+ with it. The client pins the certificate by SHA-256 fingerprint on
//! first connect (TOFU) and refuses to talk to any other certificate afterwards.

pub mod client;
pub mod server;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Errors surfaced by the transport layer.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("auth failed: {0}")]
    Auth(String),
    #[error("tls/certificate error: {0}")]
    Tls(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("config error: {0}")]
    Config(String),
}

/// Generate a fresh random pairing token (43-char base64url of 32 random bytes).
pub fn generate_token() -> Result<String, TransportError> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).map_err(|e| TransportError::Config(format!("rng: {e}")))?;
    Ok(base64url(&buf))
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let chars = [(n >> 18) & 63, (n >> 12) & 63, (n >> 6) & 63, n & 63];
        let keep = match chunk.len() {
            1 => 2,
            2 => 3,
            _ => 4,
        };
        for c in chars.iter().take(keep) {
            out.push(TABLE[*c as usize] as char);
        }
    }
    out
}

/// Constant-time equality for token comparison (no early exit on mismatch).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Load a token from disk, or generate + persist one with `0600` permissions.
pub fn load_or_generate_token(path: &Path) -> Result<String, TransportError> {
    if let Ok(tok) = fs::read_to_string(path) {
        let tok = tok.trim();
        if !tok.is_empty() {
            return Ok(tok.to_string());
        }
    }
    let tok = generate_token()?;
    write_private(path, tok.as_bytes())?;
    Ok(tok)
}

/// Write a file with `0600` permissions (best-effort on non-unix).
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), TransportError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// SHA-256 fingerprint (lowercase hex) of a DER-encoded certificate.
pub fn cert_fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    hex(&digest)
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Client-side certificate pin store (TOFU): maps `host:port` → SHA-256 cert
/// fingerprint. Stored at `~/.config/rcc/known_hosts.json` by default.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PinStore {
    #[serde(flatten)]
    pins: std::collections::BTreeMap<String, String>,
}

impl PinStore {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.pins.get(key).map(String::as_str)
    }

    pub fn set(&mut self, key: &str, fingerprint: &str) {
        self.pins.insert(key.to_string(), fingerprint.to_string());
    }

    pub fn save(&self, path: &Path) -> Result<(), TransportError> {
        write_private(path, serde_json::to_string_pretty(self).unwrap().as_bytes())
    }
}

/// Default client pin-store path: `~/.config/rcc/known_hosts.json`.
pub fn default_pin_store_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("rcc").join("known_hosts.json"))
}

/// Default agent data dir: `~/.local/share/rcc/agent` (platform equivalent).
pub fn default_agent_data_dir() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("rcc").join("agent"))
}

/// Default client profile config path: `~/.config/rcc/config.json`.
pub fn default_client_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("rcc").join("config.json"))
}

/// Handoff bundle: everything a consumer needs to pair with an agent, produced
/// by `rcc-agent handoff` and consumed by connecting clients (`--bundle`-style
/// importers). The token
/// is an ephemeral pairing secret; bundles are written 0600 and are meant to be
/// handed over out-of-band, not stored long-term.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandoffBundle {
    pub protocol: String,
    pub url: String,
    pub token: String,
    pub cert_fingerprint: String,
    /// REST surface URL (`https://host:port`), when the agent serves one.
    /// Optional so bundles written before the REST surface still parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_url: Option<String>,
}

impl HandoffBundle {
    pub fn new(url: String, token: String, cert_fingerprint: String) -> Self {
        Self {
            protocol: rcc_core::PROTOCOL_VERSION.to_string(),
            url,
            token,
            cert_fingerprint,
            rest_url: None,
        }
    }

    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("serialize handoff bundle")
    }

    /// Parse a bundle from raw text (a file the user pasted the path of).
    pub fn parse(text: &str) -> Result<Self, TransportError> {
        serde_json::from_str(text.trim())
            .map_err(|e| TransportError::Config(format!("not a valid handoff bundle: {e}")))
    }
}

/// The one-sentence connect prompt the operator pastes into an AI agent's
/// chat (operator feedback 2027-01-01: the old multi-step prompt was too
/// intimidating). It embeds the agent URL and the pairing token and nothing
/// else — the agent discovers the REST/MCP surface at the URL itself. Auth
/// is unchanged: the token is sent as a per-request Bearer token.
pub fn connect_prompt(target: &str, token: &str) -> String {
    let mut prompt =
        format!("Go to {target} and do what it says. Use this token to authenticate: {token}.");
    if target.contains("<target-ip>") {
        prompt.push_str(" Replace <target-ip> with this computer's IP address.");
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_url_safe_and_long() {
        let t = generate_token().unwrap();
        assert_eq!(t.len(), 43);
        assert!(t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn connect_prompt_is_one_plain_sentence_with_url_and_token() {
        assert_eq!(
            connect_prompt("https://192.168.40.53:9381", "abc123token"),
            "Go to https://192.168.40.53:9381 and do what it says. Use this token to authenticate: abc123token."
        );
        // Placeholder target gets the one substitution hint appended.
        assert_eq!(
            connect_prompt("https://<target-ip>:9381", "abc123token"),
            "Go to https://<target-ip>:9381 and do what it says. Use this token to authenticate: abc123token. Replace <target-ip> with this computer's IP address."
        );
    }

    #[test]
    fn ct_eq_behaves() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn base64url_known_vectors() {
        assert_eq!(base64url(&[]), "");
        assert_eq!(base64url(&[0xff]), "_w"); // 111111|11+pad -> '_' 'w'
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
    }

    #[test]
    fn pin_store_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rcc-pin-test-{}", std::process::id()));
        let path = dir.join("known_hosts.json");
        let _ = std::fs::remove_file(&path);
        let mut store = PinStore::load(&path);
        assert!(store.get("h:1").is_none());
        store.set("h:1", "deadbeef");
        store.save(&path).unwrap();
        let reloaded = PinStore::load(&path);
        assert_eq!(reloaded.get("h:1"), Some("deadbeef"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn handoff_bundle_roundtrip() {
        let bundle = HandoffBundle::new(
            "wss://192.168.40.121:9381".into(),
            "tok".into(),
            "fp".into(),
        );
        assert_eq!(bundle.protocol, rcc_core::PROTOCOL_VERSION);
        let text = bundle.to_json_pretty();
        let parsed = HandoffBundle::parse(&text).unwrap();
        assert_eq!(parsed.url, bundle.url);
        assert_eq!(parsed.token, bundle.token);
        assert_eq!(parsed.cert_fingerprint, bundle.cert_fingerprint);
        assert_eq!(parsed.protocol, rcc_core::PROTOCOL_VERSION);
    }

    #[test]
    fn handoff_bundle_parse_rejects_garbage() {
        assert!(HandoffBundle::parse("hello").is_err());
        assert!(HandoffBundle::parse("{\"url\":\"x\"}").is_err());
    }
}
