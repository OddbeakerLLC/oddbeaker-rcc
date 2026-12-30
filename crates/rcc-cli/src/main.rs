//! rcc-cli — thin JSON-RPC client for oddbeaker-rcc.
//!
//! Agent-agnostic on purpose: any agent (BizAgent via a future MCP server,
//! Hermes, OpenClaw) or plain script can drive an rcc-agent through the same
//! documented protocol (protocol/PROTOCOL.md). This CLI is the reference
//! non-MCP client.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use rcc_core::{methods, ScreenshotParams};
use rcc_transport::{client, PinStore};

#[derive(Parser, Debug)]
#[command(
    name = "rcc-cli",
    about = "RCC client: drive an rcc-agent over TLS+token auth"
)]
struct Args {
    /// Agent URL, e.g. wss://host:9381
    #[arg(long, default_value = "wss://127.0.0.1:9381")]
    url: String,
    /// File containing the pairing token (single line).
    #[arg(long)]
    token_file: Option<PathBuf>,
    /// Pin-store path (default: ~/.config/rcc/known_hosts.json). First connect
    /// learns (TOFU-pins) the agent's self-signed cert fingerprint.
    #[arg(long)]
    pin_store: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Liveness/compatibility check.
    Ping,
    /// List displays with id, bounds, scale factor.
    ListDisplays,
    /// Capture a screenshot; writes a JPEG file and prints metadata.
    Screenshot {
        /// Display id (default: primary).
        #[arg(long)]
        display: Option<u64>,
        /// Region as x,y,width,height (display-local pixels).
        #[arg(long, value_parser = parse_region)]
        region: Option<rcc_core::Region>,
        /// JPEG quality 1..=100 (default 80).
        #[arg(long)]
        quality: Option<u8>,
        /// Output file (default: ./screenshot.jpg).
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// Generic JSON-RPC call — interim test client for the input methods
    /// (mouse_move, mouse_click, mouse_double_click, mouse_drag, scroll,
    /// key, type_text) until they get dedicated subcommands.
    Call {
        /// Method name, e.g. mouse_move.
        method: String,
        /// Params as a JSON object literal, e.g. '{"x":100,"y":200}'.
        params: Option<String>,
    },
}

fn parse_region(s: &str) -> Result<rcc_core::Region, String> {
    let parts: Vec<_> = s.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err("expected x,y,width,height".into());
    }
    let nums: Result<Vec<i64>, _> = parts.iter().map(|p| p.parse::<i64>()).collect();
    let nums = nums.map_err(|e| format!("bad number in region: {e}"))?;
    if nums.len() != 4 {
        return Err("expected 4 numbers".into());
    }
    let (x, y, w, h) = (nums[0], nums[1], nums[2], nums[3]);
    if w < 0 || h < 0 || w > u32::MAX as i64 || h > u32::MAX as i64 {
        return Err("width/height out of range".into());
    }
    Ok(rcc_core::Region {
        x: x as i32,
        y: y as i32,
        width: w as u32,
        height: h as u32,
    })
}

fn read_token(path: Option<&PathBuf>) -> Result<String, String> {
    let path = path
        .cloned()
        .or_else(|| std::env::var("RCC_TOKEN_FILE").ok().map(PathBuf::from))
        .ok_or_else(|| "no --token-file (or RCC_TOKEN_FILE) given".to_string())?;
    std::fs::read_to_string(&path)
        .map(|t| t.trim().to_string())
        .map_err(|e| format!("cannot read token file {}: {e}", path.display()))
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let args = Args::parse();
    let token = read_token(args.token_file.as_ref())?;
    let pin_path = args
        .pin_store
        .clone()
        .or_else(rcc_transport::default_pin_store_path)
        .ok_or_else(|| "no config dir for pin store; pass --pin-store".to_string())?;
    let host_key = host_key_of(&args.url)?;
    let store = PinStore::load(&pin_path);

    let outcome = client::connect(&args.url, &token, &host_key, &store, &pin_path)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(fp) = &outcome.newly_pinned {
        eprintln!(
            "first connect: pinned agent certificate fingerprint {fp} (saved to {})",
            pin_path.display()
        );
    }
    let mut conn = outcome.connection;

    let response = match &args.command {
        Command::Ping => conn.call(methods::PING, None).await,
        Command::ListDisplays => conn.call(methods::LIST_DISPLAYS, None).await,
        Command::Screenshot {
            display,
            region,
            quality,
            ..
        } => {
            let params = ScreenshotParams {
                display: *display,
                region: region.clone(),
                format: None, // jpeg default
                quality: *quality,
            };
            let params = serde_json::to_value(&params).map_err(|e| e.to_string())?;
            conn.call(methods::SCREENSHOT, Some(params)).await
        }
        Command::Call { method, params } => {
            let params = match params {
                Some(raw) => {
                    Some(serde_json::from_str(raw).map_err(|e| format!("bad params JSON: {e}"))?)
                }
                None => None,
            };
            conn.call(method, params).await
        }
    }
    .map_err(|e| e.to_string())?;

    if let Some(err) = response.error {
        conn.close().await;
        return Err(format!("agent error {}: {}", err.code, err.message));
    }
    conn.close().await;
    let result = response.result.unwrap_or(serde_json::Value::Null);

    match &args.command {
        Command::Screenshot { out, .. } => {
            let shot: rcc_core::ScreenshotResult =
                serde_json::from_value(result).map_err(|e| e.to_string())?;
            let bytes = base64_decode(&shot.data_base64)?;
            let out = out
                .clone()
                .unwrap_or_else(|| PathBuf::from("screenshot.jpg"));
            std::fs::write(&out, &bytes).map_err(|e| format!("write {}: {e}", out.display()))?;
            println!(
                "wrote {} ({}x{}, display {}, {} bytes)",
                out.display(),
                shot.width,
                shot.height,
                shot.display,
                bytes.len()
            );
        }
        _ => println!("{}", serde_json::to_string_pretty(&result).unwrap()),
    }
    Ok(())
}

fn host_key_of(url: &str) -> Result<String, String> {
    let rest = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("ws://"))
        .ok_or_else(|| "url must start with wss:// (or ws:// for tests)".to_string())?;
    let host = rest.split('/').next().unwrap_or(rest);
    Ok(host.to_string())
}

fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    // Minimal std-only base64 decode (standard alphabet, padding optional).
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a') as u32 + 26),
            b'0'..=b'9' => Some((c - b'0') as u32 + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<_> = s.bytes().filter(|b| !b" \n\r\t".contains(b)).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buf = 0u32;
    let mut n = 0;
    for &c in &bytes {
        if c == b'=' {
            break;
        }
        let v = val(c).ok_or_else(|| format!("bad base64 char {:?}", c as char))?;
        buf = (buf << 6) | v;
        n += 1;
        if n == 4 {
            out.push((buf >> 16) as u8);
            out.push((buf >> 8) as u8);
            out.push(buf as u8);
            buf = 0;
            n = 0;
        }
    }
    match n {
        0 => {}
        2 => out.push((buf >> 4) as u8),
        3 => {
            out.push((buf >> 10) as u8);
            out.push((buf >> 2) as u8);
        }
        _ => return Err("truncated base64".into()),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_extracts_host_port() {
        assert_eq!(
            host_key_of("wss://example.com:9381").unwrap(),
            "example.com:9381"
        );
        assert_eq!(
            host_key_of("wss://127.0.0.1:9381/").unwrap(),
            "127.0.0.1:9381"
        );
        assert!(host_key_of("https://x").is_err());
    }

    #[test]
    fn base64_decode_roundtrip() {
        assert_eq!(base64_decode("Zm9v").unwrap(), b"foo");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert_eq!(base64_decode("Zm8=").unwrap(), b"fo");
        assert_eq!(base64_decode("_w").unwrap(), vec![0xff]); // url-safe alphabet
    }

    #[test]
    fn region_parser() {
        let r = parse_region("10, 20, 300, 200").unwrap();
        assert_eq!(
            r,
            rcc_core::Region {
                x: 10,
                y: 20,
                width: 300,
                height: 200
            }
        );
        assert!(parse_region("1,2,3").is_err());
    }
}
