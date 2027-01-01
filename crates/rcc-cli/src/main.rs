//! rcc-cli — thin JSON-RPC client for oddbeaker-rcc.
//!
//! Agent-agnostic on purpose: any agent (BizAgent via a future MCP server,
//! Hermes, OpenClaw) or plain script can drive an rcc-agent through the same
//! documented protocol (protocol/PROTOCOL.md). This CLI is the reference
//! non-MCP client.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use rcc_core::{
    methods, KeyDirection, KeyParams, Modifier, MouseButton, MouseClickParams,
    MouseDoubleClickParams, MouseDragParams, MouseMoveParams, Point, ScreenshotParams,
    ScrollDirection, ScrollParams, TypeTextParams,
};
use rcc_transport::{client, PinStore};

mod mcp;
mod setup;

#[derive(Parser, Debug)]
#[command(
    name = "rcc-cli",
    about = "RCC client: drive an rcc-agent over TLS+token auth"
)]
struct Args {
    /// Agent URL, e.g. https://host:9381. Defaults to the saved profile
    /// (setup) or https://127.0.0.1:9381.
    #[arg(long)]
    url: Option<String>,
    /// File containing the pairing token (single line). Falls back to
    /// RCC_TOKEN_FILE when neither a flag nor a saved profile provides one.
    #[arg(long)]
    token_file: Option<PathBuf>,
    /// Named connection profile saved by `rcc-cli setup` (default: the
    /// config's default profile, if any).
    #[arg(long)]
    profile: Option<String>,
    /// Pin-store path (default: ~/.config/rcc/known_hosts.json). First connect
    /// learns (TOFU-pins) the agent's self-signed cert fingerprint.
    #[arg(long)]
    pin_store: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Interactive setup wizard: discover/add an agent, pair, verify, and save
    /// a named profile so later runs need no --url/--token-file.
    Setup {
        /// Agent address (host[:port] or wss://host:port). Skips the prompt.
        #[arg(long)]
        url: Option<String>,
        /// File containing the pairing token. Skips the token prompt.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// Handoff bundle written by `rcc-agent handoff --out` (JSON with
        /// url + token + cert fingerprint).
        #[arg(long)]
        bundle: Option<PathBuf>,
        /// Profile name to save (default prompt: "default").
        #[arg(long)]
        name: Option<String>,
        /// Scan a subnet for rcc-agents before prompting.
        #[arg(long)]
        discover: bool,
        /// Subnet to scan with --discover, e.g. 192.168.40.0/24.
        #[arg(long)]
        cidr: Option<String>,
        /// Port used for discovery and for bare-host targets (default 9381).
        #[arg(long, default_value_t = 9381)]
        port: u16,
        /// Per-host probe timeout in milliseconds.
        #[arg(long, default_value_t = 750)]
        timeout_ms: u64,
        /// Non-interactive: require --url, --token-file/--bundle and --name.
        #[arg(long)]
        yes: bool,
    },
    /// Liveness/compatibility check.
    Ping,
    /// List displays with id, bounds, scale factor.
    ListDisplays,
    /// Capture a screenshot; writes a JPEG file and prints metadata.
    Screenshot {
        /// Display id (default: primary).
        #[arg(long)]
        display: Option<u64>,
        /// Capture every display (POST /screenshot {"display":"all"});
        /// writes screenshot-<id>.jpg per display.
        #[arg(long)]
        all: bool,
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
    /// Generic JSON-RPC call — escape hatch for any method (including future
    /// ones) without a dedicated subcommand.
    Call {
        /// Method name, e.g. mouse_move.
        method: String,
        /// Params as a JSON object literal, e.g. '{"x":100,"y":200}'.
        params: Option<String>,
    },
    /// Run an MCP (Model Context Protocol) server on stdin/stdout that
    /// exposes the RCC operations as tools. Connects to the agent with the
    /// usual --url/--token-file/--profile resolution; MCP-capable agent
    /// frameworks then drive the machine with zero client code.
    Mcp {
        /// Agent URL, e.g. wss://host:9381 (same resolution as other
        /// subcommands: flag > saved profile > loopback default).
        #[arg(long)]
        url: Option<String>,
        /// File containing the pairing token.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// Named connection profile saved by `rcc-cli setup`.
        #[arg(long)]
        profile: Option<String>,
    },
    /// Move the mouse cursor to absolute coordinates.
    MouseMove {
        /// Display id (default: primary).
        #[arg(long)]
        display: Option<u64>,
        /// Absolute screen X coordinate.
        #[arg(long)]
        x: i32,
        /// Absolute screen Y coordinate.
        #[arg(long)]
        y: i32,
    },
    /// Press/release a mouse button at the current or given position.
    MouseClick {
        /// Display id (default: primary).
        #[arg(long)]
        display: Option<u64>,
        /// Absolute screen X coordinate (default: current cursor position).
        #[arg(long)]
        x: Option<i32>,
        /// Absolute screen Y coordinate (default: current cursor position).
        #[arg(long)]
        y: Option<i32>,
        /// left | middle | right (default: left).
        #[arg(long, value_parser = parse_button, default_value = "left")]
        button: MouseButton,
        /// Number of clicks, 1 = single, 2 = double (default: 1).
        #[arg(long)]
        count: Option<u32>,
    },
    /// Double-click (left button) at the current or given position.
    MouseDoubleClick {
        /// Display id (default: primary).
        #[arg(long)]
        display: Option<u64>,
        #[arg(long)]
        x: Option<i32>,
        #[arg(long)]
        y: Option<i32>,
    },
    /// Press-hold-move-release drag.
    MouseDrag {
        /// Display id (default: primary).
        #[arg(long)]
        display: Option<u64>,
        /// Start point as x,y.
        #[arg(long, value_parser = parse_point)]
        from: Point,
        /// End point as x,y.
        #[arg(long, value_parser = parse_point)]
        to: Point,
        /// left | middle | right (default: left).
        #[arg(long, value_parser = parse_button, default_value = "left")]
        button: MouseButton,
    },
    /// Scroll by a number of clicks in a direction.
    Scroll {
        /// Display id (default: primary).
        #[arg(long)]
        display: Option<u64>,
        /// Absolute screen X coordinate (default: current cursor position).
        #[arg(long)]
        x: Option<i32>,
        /// Absolute screen Y coordinate (default: current cursor position).
        #[arg(long)]
        y: Option<i32>,
        /// Number of scroll clicks (> 0).
        #[arg(long)]
        delta: u32,
        /// up | down | left | right.
        #[arg(long, value_parser = parse_direction)]
        direction: ScrollDirection,
    },
    /// Send a key event with optional modifiers.
    Key {
        /// Key name (X keysym name such as Return, F1, space) or a single character.
        #[arg(long)]
        key: String,
        /// Comma-separated modifiers: ctrl,alt,shift,super.
        #[arg(long, value_delimiter = ',', value_parser = parse_modifier)]
        modifiers: Option<Vec<Modifier>>,
        /// tap | press | release (default: tap).
        #[arg(long, value_parser = parse_key_direction, default_value = "tap")]
        direction: KeyDirection,
    },
    /// Type a unicode string as if typed on a keyboard.
    TypeText {
        /// The text to type.
        text: String,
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

fn parse_button(s: &str) -> Result<MouseButton, String> {
    match s.to_ascii_lowercase().as_str() {
        "left" => Ok(MouseButton::Left),
        "middle" => Ok(MouseButton::Middle),
        "right" => Ok(MouseButton::Right),
        _ => Err("expected left | middle | right".into()),
    }
}

fn parse_direction(s: &str) -> Result<ScrollDirection, String> {
    match s.to_ascii_lowercase().as_str() {
        "up" => Ok(ScrollDirection::Up),
        "down" => Ok(ScrollDirection::Down),
        "left" => Ok(ScrollDirection::Left),
        "right" => Ok(ScrollDirection::Right),
        _ => Err("expected up | down | left | right".into()),
    }
}

fn parse_key_direction(s: &str) -> Result<KeyDirection, String> {
    match s.to_ascii_lowercase().as_str() {
        "tap" => Ok(KeyDirection::Tap),
        "press" => Ok(KeyDirection::Press),
        "release" => Ok(KeyDirection::Release),
        _ => Err("expected tap | press | release".into()),
    }
}

fn parse_modifier(s: &str) -> Result<Modifier, String> {
    match s.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Ok(Modifier::Ctrl),
        "alt" => Ok(Modifier::Alt),
        "shift" => Ok(Modifier::Shift),
        "super" | "win" | "cmd" => Ok(Modifier::Super),
        _ => Err("expected ctrl | alt | shift | super".into()),
    }
}

fn parse_point(s: &str) -> Result<Point, String> {
    let parts: Vec<_> = s.split(',').map(str::trim).collect();
    if parts.len() != 2 {
        return Err("expected x,y".into());
    }
    let x = parts[0].parse::<i32>().map_err(|e| format!("bad x: {e}"))?;
    let y = parts[1].parse::<i32>().map_err(|e| format!("bad y: {e}"))?;
    Ok(Point { x, y })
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
    let pin_path = args
        .pin_store
        .clone()
        .or_else(rcc_transport::default_pin_store_path)
        .ok_or_else(|| "no config dir for pin store; pass --pin-store".to_string())?;

    // The setup wizard runs its own connect/verify/save flow.
    if let Command::Setup {
        url,
        token_file,
        bundle,
        name,
        discover,
        cidr,
        port,
        timeout_ms,
        yes,
    } = &args.command
    {
        let sargs = setup::SetupArgs {
            url: url.clone(),
            token_file: token_file.clone(),
            bundle: bundle.clone(),
            name: name.clone(),
            discover: *discover,
            cidr: cidr.clone(),
            port: *port,
            timeout_ms: *timeout_ms,
            yes: *yes,
        };
        return setup::run_setup(&sargs, &pin_path).await;
    }

    // The MCP server keeps the connection open for the whole stdio session.
    if let Command::Mcp {
        url,
        token_file,
        profile,
    } = &args.command
    {
        return run_mcp(url.clone(), token_file.clone(), profile.clone(), &pin_path).await;
    }

    // Flags > saved profile (named or default) > built-in loopback default.
    let config_path = rcc_transport::default_client_config_path()
        .unwrap_or_else(|| PathBuf::from("/nonexistent/rcc/config.json"));
    let resolved = setup::resolve_connection(
        args.url.clone(),
        args.token_file.clone(),
        args.profile.clone(),
        &config_path,
    )?;
    let token = read_token(resolved.token_file.as_ref())?;
    let host_key = host_key_of(&resolved.url)?;
    let store = PinStore::load(&pin_path);

    let outcome = client::connect(&resolved.url, &token, &host_key, &store, &pin_path)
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
        // Handled (and returned) before the connect path above.
        Command::Setup { .. } => return Err("internal: setup reached the RPC dispatch path".into()),
        Command::Mcp { .. } => return Err("internal: mcp reached the RPC dispatch path".into()),
        Command::Ping => conn.call(methods::PING, None).await,
        Command::ListDisplays => conn.call(methods::LIST_DISPLAYS, None).await,
        Command::Screenshot {
            display,
            region,
            quality,
            all,
            ..
        } => {
            if *all {
                let mut params = serde_json::json!({ "display": "all" });
                if let Some(q) = quality {
                    params["quality"] = serde_json::json!(q);
                }
                if let Some(r) = region {
                    params["region"] = serde_json::to_value(r).map_err(|e| e.to_string())?;
                }
                conn.call(methods::SCREENSHOT, Some(params)).await
            } else {
                let params = ScreenshotParams {
                    display: *display,
                    region: region.clone(),
                    format: None, // jpeg default
                    quality: *quality,
                };
                let params = serde_json::to_value(&params).map_err(|e| e.to_string())?;
                conn.call(methods::SCREENSHOT, Some(params)).await
            }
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
        Command::MouseMove { display, x, y } => {
            let params = MouseMoveParams {
                display: *display,
                x: *x,
                y: *y,
            };
            call_params(&mut conn, methods::MOUSE_MOVE, &params).await
        }
        Command::MouseClick {
            display,
            x,
            y,
            button,
            count,
        } => {
            let params = MouseClickParams {
                display: *display,
                x: *x,
                y: *y,
                button: *button,
                count: *count,
            };
            call_params(&mut conn, methods::MOUSE_CLICK, &params).await
        }
        Command::MouseDoubleClick { display, x, y } => {
            let params = MouseDoubleClickParams {
                display: *display,
                x: *x,
                y: *y,
            };
            call_params(&mut conn, methods::MOUSE_DOUBLE_CLICK, &params).await
        }
        Command::MouseDrag {
            display,
            from,
            to,
            button,
        } => {
            let params = MouseDragParams {
                display: *display,
                from: *from,
                to: *to,
                button: Some(*button),
            };
            call_params(&mut conn, methods::MOUSE_DRAG, &params).await
        }
        Command::Scroll {
            display,
            x,
            y,
            delta,
            direction,
        } => {
            let params = ScrollParams {
                display: *display,
                x: *x,
                y: *y,
                delta: *delta,
                direction: *direction,
            };
            call_params(&mut conn, methods::SCROLL, &params).await
        }
        Command::Key {
            key,
            modifiers,
            direction,
        } => {
            let params = KeyParams {
                key: key.clone(),
                modifiers: modifiers.clone(),
                direction: Some(*direction),
            };
            call_params(&mut conn, methods::KEY, &params).await
        }
        Command::TypeText { text } => {
            let params = TypeTextParams { text: text.clone() };
            call_params(&mut conn, methods::TYPE_TEXT, &params).await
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
            if result.is_array() {
                // display:"all": one JPEG per display.
                let dir = out.clone().unwrap_or_else(|| PathBuf::from("."));
                for shot in result.as_array().unwrap() {
                    let shot: rcc_core::ScreenshotResult =
                        serde_json::from_value(shot.clone()).map_err(|e| e.to_string())?;
                    let bytes = base64_decode(&shot.data_base64)?;
                    let path = dir.join(format!("screenshot-{}.jpg", shot.display));
                    std::fs::write(&path, &bytes)
                        .map_err(|e| format!("write {}: {e}", path.display()))?;
                    println!(
                        "wrote {} ({}x{}, display {}, {} bytes)",
                        path.display(),
                        shot.width,
                        shot.height,
                        shot.display,
                        bytes.len()
                    );
                }
            } else {
                let shot: rcc_core::ScreenshotResult =
                    serde_json::from_value(result).map_err(|e| e.to_string())?;
                let bytes = base64_decode(&shot.data_base64)?;
                let out = out
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("screenshot.jpg"));
                std::fs::write(&out, &bytes)
                    .map_err(|e| format!("write {}: {e}", out.display()))?;
                println!(
                    "wrote {} ({}x{}, display {}, {} bytes)",
                    out.display(),
                    shot.width,
                    shot.height,
                    shot.display,
                    bytes.len()
                );
            }
        }
        _ => println!("{}", serde_json::to_string_pretty(&result).unwrap()),
    }
    Ok(())
}

/// MCP stdio server: connect like any other subcommand, then translate MCP
/// `tools/call` frames into RCC JSON-RPC calls until stdin closes.
async fn run_mcp(
    url: Option<String>,
    token_file: Option<PathBuf>,
    profile: Option<String>,
    pin_path: &std::path::Path,
) -> Result<(), String> {
    let config_path = rcc_transport::default_client_config_path()
        .unwrap_or_else(|| PathBuf::from("/nonexistent/rcc/config.json"));
    let resolved = setup::resolve_connection(url, token_file, profile, &config_path)?;
    let token = read_token(resolved.token_file.as_ref())?;
    let host_key = host_key_of(&resolved.url)?;
    let store = PinStore::load(pin_path);
    let outcome = client::connect(&resolved.url, &token, &host_key, &store, pin_path)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(fp) = &outcome.newly_pinned {
        eprintln!(
            "first connect: pinned agent certificate fingerprint {fp} (saved to {})",
            pin_path.display()
        );
    }
    let mut conn = outcome.connection;
    eprintln!(
        "rcc-mcp: connected to {} — serving RCC tools on stdio (MCP {})",
        resolved.url,
        mcp::SUPPORTED_PROTOCOL_VERSIONS[mcp::SUPPORTED_PROTOCOL_VERSIONS.len() - 1]
    );
    let result = mcp::run_stdio(&mut conn).await;
    conn.close().await;
    result
}

/// Serialize typed params and issue one RPC call.
async fn call_params<P: serde::Serialize>(
    conn: &mut rcc_transport::client::Connection,
    method: &str,
    params: &P,
) -> Result<rcc_core::Response, rcc_transport::TransportError> {
    let value = serde_json::to_value(params)
        .map_err(|e| rcc_transport::TransportError::Protocol(format!("serialize params: {e}")))?;
    conn.call(method, Some(value)).await
}

fn host_key_of(url: &str) -> Result<String, String> {
    rcc_transport::client::authority_of(url).map_err(|e| e.to_string())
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
            host_key_of("https://example.com:9381").unwrap(),
            "example.com:9381"
        );
        assert_eq!(
            host_key_of("https://127.0.0.1:9381/").unwrap(),
            "127.0.0.1:9381"
        );
        // Pre-MVP wss:// profiles still resolve (same authority form).
        assert_eq!(
            host_key_of("wss://127.0.0.1:9381").unwrap(),
            "127.0.0.1:9381"
        );
        assert!(host_key_of("ftp://x").is_err());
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

    #[test]
    fn button_parser() {
        assert_eq!(parse_button("left").unwrap(), MouseButton::Left);
        assert_eq!(parse_button("RIGHT").unwrap(), MouseButton::Right);
        assert_eq!(parse_button("middle").unwrap(), MouseButton::Middle);
        assert!(parse_button("up").is_err());
        assert!(parse_button("").is_err());
    }

    #[test]
    fn direction_parser() {
        assert_eq!(parse_direction("up").unwrap(), ScrollDirection::Up);
        assert_eq!(parse_direction("Down").unwrap(), ScrollDirection::Down);
        assert_eq!(parse_direction("left").unwrap(), ScrollDirection::Left);
        assert_eq!(parse_direction("right").unwrap(), ScrollDirection::Right);
        assert!(parse_direction("north").is_err());
    }

    #[test]
    fn key_direction_parser() {
        assert_eq!(parse_key_direction("tap").unwrap(), KeyDirection::Tap);
        assert_eq!(parse_key_direction("PRESS").unwrap(), KeyDirection::Press);
        assert_eq!(
            parse_key_direction("release").unwrap(),
            KeyDirection::Release
        );
        assert!(parse_key_direction("hold").is_err());
    }

    #[test]
    fn modifier_parser() {
        assert_eq!(parse_modifier("ctrl").unwrap(), Modifier::Ctrl);
        assert_eq!(parse_modifier("control").unwrap(), Modifier::Ctrl);
        assert_eq!(parse_modifier("Alt").unwrap(), Modifier::Alt);
        assert_eq!(parse_modifier("shift").unwrap(), Modifier::Shift);
        assert_eq!(parse_modifier("super").unwrap(), Modifier::Super);
        assert_eq!(parse_modifier("win").unwrap(), Modifier::Super);
        assert!(parse_modifier("hyper").is_err());
    }

    #[test]
    fn point_parser() {
        assert_eq!(parse_point("100, 200").unwrap(), Point { x: 100, y: 200 });
        assert_eq!(parse_point("-5,0").unwrap(), Point { x: -5, y: 0 });
        assert!(parse_point("1,2,3").is_err());
        assert!(parse_point("a,b").is_err());
    }

    #[test]
    fn input_params_serialize_to_protocol_shapes() {
        // The dedicated subcommands must produce exactly the wire shapes the
        // generic `call` subcommand used before them.
        let click = MouseClickParams {
            display: None,
            x: Some(10),
            y: Some(20),
            button: MouseButton::Left,
            count: Some(2),
        };
        assert_eq!(
            serde_json::to_value(&click).unwrap(),
            serde_json::json!({"x": 10, "y": 20, "button": "left", "count": 2})
        );
        let key = KeyParams {
            key: "Return".into(),
            modifiers: Some(vec![Modifier::Ctrl, Modifier::Shift]),
            direction: Some(KeyDirection::Tap),
        };
        assert_eq!(
            serde_json::to_value(&key).unwrap(),
            serde_json::json!({"key": "Return", "modifiers": ["ctrl", "shift"], "direction": "tap"})
        );
        let drag = MouseDragParams {
            display: Some(1),
            from: Point { x: 0, y: 0 },
            to: Point { x: 30, y: 40 },
            button: Some(MouseButton::Right),
        };
        assert_eq!(
            serde_json::to_value(&drag).unwrap(),
            serde_json::json!({"display": 1, "from": {"x": 0, "y": 0}, "to": {"x": 30, "y": 40}, "button": "right"})
        );
    }
}
