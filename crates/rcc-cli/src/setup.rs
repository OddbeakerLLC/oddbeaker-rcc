//! `rcc-cli setup` — the setup/installer UI: an interactive wizard (plus
//! scriptable flags) that takes a user from zero to a paired, verified client
//! profile without hand-editing any config.
//!
//! Flow: discover or name a target agent (`host:port`), supply the pairing
//! token (pasted, a token file, or a `rcc-agent handoff` bundle), connect with
//! TOFU pinning, verify with `ping` + `list_displays`, then save a named
//! profile to `~/.config/rcc/config.json` so later runs need no flags.
//!
//! Tokens are never stored in the config JSON — the profile references a
//! `0600` token file under `profiles/` (see docs/SECURITY.md).

use std::collections::BTreeMap;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use rcc_transport::{client, HandoffBundle, PinStore};

/// Named client profiles: `url` + path to a 0600 token file.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ClientConfig {
    #[serde(default)]
    pub default_profile: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub url: String,
    pub token_file: String,
}

impl ClientConfig {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        rcc_transport::write_private(path, serde_json::to_string_pretty(self).unwrap().as_bytes())
            .map_err(|e| format!("write config {}: {e}", path.display()))
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.get(name)
    }
}

/// Connection settings after flag/profile resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub url: String,
    pub token_file: Option<PathBuf>,
}

/// Precedence: explicit flags > named profile (or the config's default
/// profile) > built-in loopback default with no token source.
pub fn resolve_connection(
    flag_url: Option<String>,
    flag_token_file: Option<PathBuf>,
    profile_name: Option<String>,
    config_path: &Path,
) -> Result<Resolved, String> {
    let config = ClientConfig::load(config_path);
    let profile =
        match profile_name.or_else(|| config.default_profile.clone()) {
            Some(name) => Some(config.profile(&name).ok_or_else(|| {
                format!("no profile named {name:?} in {}", config_path.display())
            })?),
            None => None,
        };
    let url = flag_url
        .or_else(|| profile.map(|p| p.url.clone()))
        .unwrap_or_else(|| "https://127.0.0.1:9381".to_string());
    let token_file = flag_token_file.or_else(|| profile.map(|p| PathBuf::from(&p.token_file)));
    Ok(Resolved { url, token_file })
}

/// Accept `host:port`, bare `host` (default port appended), or a full
/// `https://host:port` URL; always returns a canonical `https://` URL. A
/// pre-MVP `wss://` URL is accepted and canonicalized to `https://` (same
/// authority form — the MVP serves REST on the old WebSocket port).
pub fn normalize_target(raw: &str, default_port: u16) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("empty target".into());
    }
    if let Some(rest) = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("wss://"))
    {
        let host = rest.split('/').next().unwrap_or(rest);
        if host.is_empty() {
            return Err("URL has no host".into());
        }
        return Ok(format!("https://{host}"));
    }
    if raw.starts_with("ws://") || raw.starts_with("http://") {
        return Err("target must be https:// (or a bare host[:port])".into());
    }
    if raw.contains('/') {
        return Err("target must be host[:port] or an https:// URL".into());
    }
    let host_port = if raw.contains(':') {
        let mut parts = raw.split(':');
        let host = parts.next().unwrap_or("");
        let port = parts
            .next()
            .ok_or_else(|| "bad host:port".to_string())?
            .parse::<u16>()
            .map_err(|e| format!("bad port: {e}"))?;
        if parts.next().is_some() || host.is_empty() {
            return Err("bad host:port (IPv6: pass a full https:// URL)".into());
        }
        let _ = port;
        raw.to_string()
    } else {
        format!("{raw}:{default_port}")
    };
    Ok(format!("https://{host_port}"))
}

/// Enumerate candidate addresses from `a.b.c.d/len` or a single IP.
/// Network + broadcast addresses are excluded (for prefixes < 31); the result
/// is capped so a typo like /0 cannot fan out into millions of probes.
pub fn parse_cidr(s: &str) -> Result<Vec<IpAddr>, String> {
    let s = s.trim();
    let (ip_part, len) = match s.split_once('/') {
        Some((ip, len)) => (ip, Some(len)),
        None => (s, None),
    };
    let ip: std::net::Ipv4Addr = ip_part
        .parse()
        .map_err(|e| format!("bad IPv4 address {ip_part:?}: {e}"))?;
    let Some(len) = len else {
        return Ok(vec![IpAddr::V4(ip)]);
    };
    let len: u32 = len.parse().map_err(|e| format!("bad prefix length: {e}"))?;
    if len > 32 {
        return Err("prefix length must be 0..=32".into());
    }
    let base = u32::from(ip);
    let size = 1u64 << (32 - len);
    if size > 4096 {
        return Err(format!(
            "subnet too large to scan ({size} addresses); use /20 or smaller"
        ));
    }
    let network = base & (u32::MAX << (32 - len));
    let mut out = Vec::new();
    let start = if len >= 31 { 0 } else { 1 };
    let end = if len >= 31 { size } else { size - 1 };
    for i in start..end {
        out.push(IpAddr::V4(std::net::Ipv4Addr::from(network + i as u32)));
    }
    Ok(out)
}

/// One discovered rcc-agent endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub url: String,
    pub fingerprint: String,
}

/// Scan candidate addresses on `port`: TCP connect first (cheap), then a TLS +
/// unauthenticated-upgrade probe to identify real rcc-agents.
pub async fn discover(
    hosts: &[IpAddr],
    port: u16,
    timeout: Duration,
) -> Result<Vec<Discovered>, String> {
    let mut tasks = tokio::task::JoinSet::new();
    for ip in hosts {
        let ip = *ip;
        tasks.spawn(async move {
            let addr = std::net::SocketAddr::new(ip, port);
            match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(addr)).await {
                Ok(Ok(_)) => {
                    let url = format!("https://{ip}:{port}");
                    match client::probe_agent(&url, timeout).await {
                        Ok(client::Probe::Agent { fingerprint }) => {
                            Some(Discovered { url, fingerprint })
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        });
    }
    let mut found = Vec::new();
    while let Some(res) = tasks.join_next().await {
        if let Ok(Some(d)) = res {
            found.push(d);
        }
    }
    found.sort_by(|a, b| a.url.cmp(&b.url));
    Ok(found)
}

/// What the user supplied at the token prompt / `--bundle` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretSource {
    /// A bare pairing token (pasted or read from a token file).
    Token(String),
    /// A full `rcc-agent handoff` bundle (JSON).
    Bundle(HandoffBundle),
}

/// Classify pasted text: JSON → bundle; an existing file path → its contents
/// (bundle if JSON, token otherwise); anything else → a literal token.
pub fn classify_secret(raw: &str) -> Result<SecretSource, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("empty token input".into());
    }
    if raw.starts_with('{') {
        return Ok(SecretSource::Bundle(
            HandoffBundle::parse(raw).map_err(|e| e.to_string())?,
        ));
    }
    if !raw.chars().any(char::is_whitespace) {
        if let Ok(text) = std::fs::read_to_string(raw) {
            let text = text.trim();
            if text.is_empty() {
                return Err(format!("token file {raw} is empty"));
            }
            if text.starts_with('{') {
                return Ok(SecretSource::Bundle(
                    HandoffBundle::parse(text).map_err(|e| e.to_string())?,
                ));
            }
            return Ok(SecretSource::Token(text.to_string()));
        }
    }
    Ok(SecretSource::Token(raw.to_string()))
}

fn prompt(text: &str) -> Result<String, String> {
    print!("{text}");
    std::io::stdout()
        .flush()
        .map_err(|e| format!("stdout: {e}"))?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("read stdin: {e}"))?;
    Ok(line.trim().to_string())
}

/// Setup wizard arguments (clap-derived in main.rs, passed through here).
#[derive(Debug, Clone, Default)]
pub struct SetupArgs {
    pub url: Option<String>,
    pub token_file: Option<PathBuf>,
    pub bundle: Option<PathBuf>,
    pub name: Option<String>,
    pub discover: bool,
    pub cidr: Option<String>,
    pub port: u16,
    pub timeout_ms: u64,
    pub yes: bool,
}

/// Run the setup wizard. `pin_store_path` is the TOFU pin store to use.
pub async fn run_setup(args: &SetupArgs, pin_store_path: &Path) -> Result<(), String> {
    let config_path = rcc_transport::default_client_config_path()
        .ok_or_else(|| "no config dir available; set XDG_CONFIG_HOME or HOME".to_string())?;

    // 1. Secret: bundle file -> token file -> prompt (loaded first so a
    //    bundle can also supply the target URL non-interactively).
    let secret: SecretSource = if let Some(path) = &args.bundle {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read bundle {}: {e}", path.display()))?;
        SecretSource::Bundle(HandoffBundle::parse(&text).map_err(|e| e.to_string())?)
    } else if let Some(path) = &args.token_file {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read token file {}: {e}", path.display()))?;
        SecretSource::Token(text.trim().to_string())
    } else if args.yes {
        return Err("--yes requires --token-file or --bundle".into());
    } else {
        let raw = prompt("Pairing token (paste it, or give a token/bundle file path): ")?;
        classify_secret(&raw)?
    };
    let (token, bundle_url) = match &secret {
        SecretSource::Token(t) => (t.clone(), None),
        SecretSource::Bundle(b) => (b.token.clone(), Some(b.url.clone())),
    };

    // 2. Target: explicit flag > bundle URL > discovery > prompt.
    let mut discovered: Vec<Discovered> = Vec::new();
    let want_discover = args.url.is_none()
        && bundle_url.is_none()
        && (args.discover
            || (!args.yes
                && prompt("Discover agents on the LAN? [y/N] ")?.eq_ignore_ascii_case("y")));
    if want_discover {
        let cidr = match args.cidr.clone() {
            Some(c) => Some(c),
            None if args.yes => None,
            None => {
                let raw = prompt("Subnet to scan (e.g. 192.168.40.0/24, Enter to skip): ")?;
                if raw.is_empty() {
                    None
                } else {
                    Some(raw)
                }
            }
        };
        if let Some(cidr) = cidr {
            let hosts = parse_cidr(&cidr)?;
            println!("scanning {} addresses on port {}…", hosts.len(), args.port);
            discovered =
                discover(&hosts, args.port, Duration::from_millis(args.timeout_ms)).await?;
            if discovered.is_empty() {
                println!("no rcc-agents found on {cidr}");
            }
            for (i, d) in discovered.iter().enumerate() {
                println!(
                    "  [{}] {}  (cert fingerprint {}…)",
                    i + 1,
                    d.url,
                    &d.fingerprint[..16]
                );
            }
        }
    }
    let url = if let Some(u) = &args.url {
        normalize_target(u, args.port)?
    } else if let Some(bu) = &bundle_url {
        let u = normalize_target(bu, args.port)?;
        println!("using bundle url {u}");
        u
    } else if discovered.len() == 1 {
        let url = discovered[0].url.clone();
        println!("using discovered agent {url}");
        url
    } else if args.yes {
        return Err(
            "--yes requires --url/--bundle, or --discover --cidr finding exactly one agent".into(),
        );
    } else if !discovered.is_empty() {
        let pick = prompt("Pick an agent [1-N] (or Enter to type an address): ")?;
        match pick.parse::<usize>() {
            Ok(n) if (1..=discovered.len()).contains(&n) => discovered[n - 1].url.clone(),
            _ => normalize_target(&pick, args.port)?,
        }
    } else {
        let raw = prompt("Agent address (host:port, e.g. 192.168.40.121:9381): ")?;
        if raw.is_empty() {
            return Err("no target given".into());
        }
        normalize_target(&raw, args.port)?
    };

    // 3. Profile name.
    let name = if let Some(n) = &args.name {
        n.clone()
    } else if args.yes {
        return Err("--yes requires --name".into());
    } else {
        let raw = prompt("Profile name [default]: ")?;
        if raw.is_empty() {
            "default".to_string()
        } else {
            raw
        }
    };

    // 4. Connect, pin, verify.
    println!("connecting to {url} …");
    let host_key = crate::host_key_of(&url)?;
    let store = PinStore::load(pin_store_path);
    let outcome = client::connect(&url, &token, &host_key, &store, pin_store_path)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(fp) = &outcome.newly_pinned {
        println!(
            "pinned agent certificate fingerprint {fp} (saved to {})",
            pin_store_path.display()
        );
    }
    let mut conn = outcome.connection;
    let ping = conn
        .call(rcc_core::methods::PING, None)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(err) = ping.error {
        return Err(format!("ping failed: {}", err.message));
    }
    println!(
        "ping OK: {}",
        serde_json::to_string(&ping.result.unwrap_or_default()).unwrap()
    );
    let displays = conn
        .call(rcc_core::methods::LIST_DISPLAYS, None)
        .await
        .map_err(|e| e.to_string())?;
    match displays.error {
        Some(err) => println!(
            "list_displays failed ({}): {} — pairing still saved",
            err.code, err.message
        ),
        None => println!(
            "list_displays OK: {}",
            serde_json::to_string(&displays.result.unwrap_or_default()).unwrap()
        ),
    }
    conn.close().await;

    // 5. Save the profile (token to its own 0600 file, config references it).
    let profiles_dir = config_path
        .parent()
        .ok_or_else(|| "bad config path".to_string())?
        .join("profiles");
    let token_path = profiles_dir.join(format!("{name}.token"));
    rcc_transport::write_private(&token_path, format!("{token}\n").as_bytes())
        .map_err(|e| format!("write token file: {e}"))?;
    let mut config = ClientConfig::load(&config_path);
    config.profiles.insert(
        name.clone(),
        Profile {
            url: url.clone(),
            token_file: token_path.display().to_string(),
        },
    );
    if config.default_profile.is_none() || name == "default" {
        config.default_profile = Some(name.clone());
    }
    config.save(&config_path)?;
    println!("saved profile {name:?} → {}", config_path.display());

    // 6. Usage.
    println!();
    println!("Paired. Use it with:");
    println!("  rcc-cli --profile {name} ping");
    if config.default_profile.as_deref() == Some(name.as_str()) {
        println!("  rcc-cli ping            (default profile)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_target_forms() {
        assert_eq!(
            normalize_target("192.168.40.121", 9381).unwrap(),
            "https://192.168.40.121:9381"
        );
        assert_eq!(
            normalize_target("jobe:9381", 9381).unwrap(),
            "https://jobe:9381"
        );
        assert_eq!(
            normalize_target("https://jobe:9381", 9381).unwrap(),
            "https://jobe:9381"
        );
        assert_eq!(
            normalize_target(" https://jobe:9381/ ", 9381).unwrap(),
            "https://jobe:9381"
        );
        // Pre-MVP wss:// targets canonicalize to https://.
        assert_eq!(
            normalize_target("wss://jobe:9381", 9381).unwrap(),
            "https://jobe:9381"
        );
        assert!(normalize_target("http://jobe", 9381).is_err());
        assert!(normalize_target("", 9381).is_err());
        assert!(normalize_target("jobe:99999", 9381).is_err());
    }

    #[test]
    fn cidr_parsing() {
        let hosts = parse_cidr("192.168.40.0/24").unwrap();
        assert_eq!(hosts.len(), 254);
        assert_eq!(hosts[0], IpAddr::V4("192.168.40.1".parse().unwrap()));
        assert_eq!(hosts[253], IpAddr::V4("192.168.40.254".parse().unwrap()));
        let single = parse_cidr("10.0.0.7").unwrap();
        assert_eq!(single, vec![IpAddr::V4("10.0.0.7".parse().unwrap())]);
        // /32 = exactly the one address.
        let slash32 = parse_cidr("10.0.0.7/32").unwrap();
        assert_eq!(slash32, vec![IpAddr::V4("10.0.0.7".parse().unwrap())]);
        // /30 excludes network (.0) and broadcast (.3).
        let slash30 = parse_cidr("10.0.0.0/30").unwrap();
        assert_eq!(slash30.len(), 2);
        assert_eq!(slash30[0], IpAddr::V4("10.0.0.1".parse().unwrap()));
        assert_eq!(slash30[1], IpAddr::V4("10.0.0.2".parse().unwrap()));
    }

    #[test]
    fn cidr_rejects_huge_and_bad() {
        assert!(parse_cidr("10.0.0.0/8").is_err());
        assert!(parse_cidr("10.0.0.0/33").is_err());
        assert!(parse_cidr("not-an-ip/24").is_err());
    }

    #[test]
    fn profile_roundtrip_and_precedence() {
        let dir = std::env::temp_dir().join(format!("rcc-setup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let _ = std::fs::remove_file(&path);

        // No config: flags only.
        let r = resolve_connection(
            Some("https://a:1".into()),
            Some(PathBuf::from("/t1")),
            None,
            &path,
        )
        .unwrap();
        assert_eq!(r.url, "https://a:1");
        assert_eq!(r.token_file, Some(PathBuf::from("/t1")));

        // No config, no flags: built-in default, no token.
        let r = resolve_connection(None, None, None, &path).unwrap();
        assert_eq!(r.url, "https://127.0.0.1:9381");
        assert_eq!(r.token_file, None);

        // Save two profiles; default = jobe.
        let mut config = ClientConfig::default();
        config.profiles.insert(
            "jobe".into(),
            Profile {
                url: "https://jobe:9381".into(),
                token_file: "/p/jobe.token".into(),
            },
        );
        config.profiles.insert(
            "win".into(),
            Profile {
                url: "https://win:9381".into(),
                token_file: "/p/win.token".into(),
            },
        );
        config.default_profile = Some("jobe".into());
        config.save(&path).unwrap();

        // Default profile used when no flags.
        let r = resolve_connection(None, None, None, &path).unwrap();
        assert_eq!(r.url, "https://jobe:9381");
        assert_eq!(r.token_file, Some(PathBuf::from("/p/jobe.token")));

        // Named profile.
        let r = resolve_connection(None, None, Some("win".into()), &path).unwrap();
        assert_eq!(r.url, "https://win:9381");

        // Flags beat profile.
        let r = resolve_connection(Some("https://x:1".into()), None, None, &path).unwrap();
        assert_eq!(r.url, "https://x:1");
        assert_eq!(r.token_file, Some(PathBuf::from("/p/jobe.token")));

        // Unknown profile errors.
        assert!(resolve_connection(None, None, Some("nope".into()), &path).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_secret_sources() {
        // Literal token.
        assert_eq!(
            classify_secret("abcDEF123-_").unwrap(),
            SecretSource::Token("abcDEF123-_".into())
        );
        // Bundle JSON pasted inline.
        let bundle = HandoffBundle::new("https://h:1".into(), "tok".into(), "fp".into());
        assert_eq!(
            classify_secret(&bundle.to_json_pretty()).unwrap(),
            SecretSource::Bundle(bundle.clone())
        );
        // Token file path.
        let dir = std::env::temp_dir().join(format!("rcc-secret-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tok_path = dir.join("t.token");
        std::fs::write(&tok_path, "filetoken\n").unwrap();
        assert_eq!(
            classify_secret(tok_path.to_str().unwrap()).unwrap(),
            SecretSource::Token("filetoken".into())
        );
        // Bundle file path.
        let bundle_path = dir.join("b.json");
        std::fs::write(&bundle_path, bundle.to_json_pretty()).unwrap();
        assert_eq!(
            classify_secret(bundle_path.to_str().unwrap()).unwrap(),
            SecretSource::Bundle(bundle)
        );
        assert!(classify_secret("").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
