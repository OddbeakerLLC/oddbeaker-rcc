//! RCC — the desktop app on the controlled machine.
//!
//! A small egui window + tray icon hosting the agent in-process
//! (`rcc_agent::server`): one toggle enables/disables computer control
//! (disable closes active sessions immediately), a token panel shows/copies/
//! exports the pairing token, a status line shows the listener + session
//! count + last audit event, and an About section carries version/license.
//! The GUI introduces no new protocol surface — it drives the exact
//! token/pairing machinery that `rcc-agent handoff` and `rcc-cli setup` use.
//!
//! Unsigned v1 build (operator decision): expect OS warnings on first run;
//! see docs/SECURITY.md for the security posture.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use rcc_agent::server::{regenerate_token, start_agent, AgentConfig, AgentHandle};

use crate::tray::{Tray, TrayAction, TrayState};

mod autostart;
mod tray;

/// Default TCP port the in-process agent listens on (both Local and Remote).
const DEFAULT_PORT: u16 = 9381;

/// The REST surface address for a WebSocket listen address: same host, port
/// bumped by one (9381 → 9382) — the same rule the headless agent uses.
fn rest_addr_for(addr: std::net::SocketAddr) -> std::net::SocketAddr {
    std::net::SocketAddr::new(addr.ip(), addr.port().saturating_add(1))
}

/// Control mode — what the in-process agent listens on. This replaces the old
/// hardcoded loopback bind: the radio IS the configurable listen address.
/// - Off: the agent is not listening at all (no incoming control).
/// - Local: loopback only (127.0.0.1) — the historical default behavior.
/// - Remote: all interfaces (0.0.0.0) so other machines can connect; the UI
///   shows an explicit security warning while this is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlMode {
    Off,
    Local,
    Remote,
}

impl ControlMode {
    /// The listen address for this mode, or None for Off.
    fn listen_addr(self, port: u16) -> Option<std::net::SocketAddr> {
        match self {
            ControlMode::Off => None,
            ControlMode::Local => Some(format!("127.0.0.1:{port}").parse().expect("valid addr")),
            ControlMode::Remote => Some(format!("0.0.0.0:{port}").parse().expect("valid addr")),
        }
    }

    fn from_str(s: &str) -> Option<ControlMode> {
        match s {
            "off" => Some(ControlMode::Off),
            "local" => Some(ControlMode::Local),
            "remote" => Some(ControlMode::Remote),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            ControlMode::Off => "off",
            ControlMode::Local => "local",
            ControlMode::Remote => "remote",
        }
    }
}

/// Persisted GUI settings file (in the agent data dir). Only the control mode
/// lives here today; the format is a tiny JSON object so it can grow.
fn gui_config_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("gui.json")
}

/// Load the persisted control mode. Missing file, unparsable JSON, or an
/// unknown value all fall back to Local — the historical default behavior.
fn load_mode(data_dir: &std::path::Path) -> ControlMode {
    let Ok(text) = std::fs::read_to_string(gui_config_path(data_dir)) else {
        return ControlMode::Local;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return ControlMode::Local;
    };
    value
        .get("control_mode")
        .and_then(|v| v.as_str())
        .and_then(ControlMode::from_str)
        .unwrap_or(ControlMode::Local)
}

/// Persist the control mode (0600 like the rest of the data dir). Best-effort:
/// a failed write only costs persistence across restarts, surfaced as a note.
fn save_mode(data_dir: &std::path::Path, mode: ControlMode) -> Result<(), String> {
    let json = format!("{{\"control_mode\": \"{}\"}}\n", mode.as_str());
    rcc_transport::write_private(&gui_config_path(data_dir), json.as_bytes())
        .map_err(|e| e.to_string())
}

/// Best-effort LAN IP address of this machine: the source address the OS
/// would pick to reach the internet. A UDP `connect` only performs a route
/// lookup — no packet is sent. `None` when there is no usable route.
fn local_lan_ip() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

/// Split a `wss://host:port` or `https://host:port` URL into (host, port).
/// Handles bracketed IPv6 hosts; returns `None` for anything it does not
/// understand.
fn split_authority(url: &str) -> Option<(String, String)> {
    let rest = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("https://"))?;
    if let Some(stripped) = rest.strip_prefix('[') {
        let end = stripped.find(']')?;
        let port = stripped[end + 1..].strip_prefix(':')?;
        return Some((format!("[{}]", &stripped[..end]), port.to_string()));
    }
    let (host, port) = rest.split_once(':')?;
    Some((host.to_string(), port.to_string()))
}

/// The URL the copy-prompt presents as the primary target. Hostnames often do
/// not resolve across a LAN, so the machine's LAN IP is preferred when known;
/// without one, a placeholder the user substitutes is used. Loopback URLs pass
/// through unchanged (remote control is not possible then anyway).
fn prompt_target_url(url: &str, lan_ip: Option<&str>) -> String {
    let Some((host, port)) = split_authority(url) else {
        return url.to_string();
    };
    if matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost" | "[::1]") {
        return url.to_string();
    }
    match lan_ip {
        Some(ip) => format!("wss://{ip}:{port}"),
        None => format!("wss://<target-ip>:{port}"),
    }
}

/// The REST URL the copy-prompt presents: same LAN-IP preference as the
/// WebSocket target (the REST listener is the WebSocket port + 1, same host,
/// same certificate). Loopback URLs pass through unchanged.
fn prompt_rest_url(rest_url: &str, lan_ip: Option<&str>) -> String {
    let Some((host, port)) = split_authority(rest_url) else {
        return rest_url.to_string();
    };
    if matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost" | "[::1]") {
        return rest_url.to_string();
    }
    match lan_ip {
        Some(ip) => format!("https://{ip}:{port}"),
        None => format!("https://<target-ip>:{port}"),
    }
}

/// The ready-to-paste prompt for the user's AI agent on the controlling
/// machine: real address (LAN IP), real token, real cert fingerprint. When
/// the agent serves the REST surface the prompt leads with it — plain HTTPS
/// requests are the simplest path for a generic agent (operator request,
/// 2026-12-31) — and keeps the WebSocket JSON-RPC protocol as a documented
/// alternative. Without REST it falls back to the full zero-install
/// WebSocket spec (docs/ZERO-INSTALL.md). The agent installs nothing either
/// way; the certificate fingerprint is checked with stop-on-mismatch before
/// the token is sent.
fn agent_prompt_text(
    url: &str,
    rest_url: Option<&str>,
    lan_ip: Option<&str>,
    token: &str,
    fingerprint: &str,
) -> String {
    let target = prompt_target_url(url, lan_ip);
    let rest = rest_url.map(|r| prompt_rest_url(r, lan_ip));
    let mut lines: Vec<String> = vec![
        if rest.is_some() {
            "I want you to control my computer using RCC (remote computer control). The simplest path is a small HTTPS REST API — plain HTTPS requests with JSON bodies, no libraries to install. Follow the steps in order.".to_string()
        } else {
            "I want you to control my computer using RCC (remote computer control). You need to install nothing: the connection details and protocol below are everything required to write a tiny client in a language you already have (Python 3, Node.js, …). Follow the steps in order.".to_string()
        },
        String::new(),
        "CONNECTION DETAILS".to_string(),
    ];
    if let Some(rest) = &rest {
        lines.push(format!("- REST endpoint (use this one): {rest}"));
    }
    lines.push(format!(
        "- WebSocket endpoint{}: {target}",
        if rest.is_some() { " (alternative)" } else { "" }
    ));
    lines.push(
        "- Pairing token (SECRET — never print, log, or share it; keep it in a temporary file readable only by you, or in memory, and delete it when the session ends):".to_string(),
    );
    lines.push(format!("    {token}"));
    lines.push(format!(
        "- Expected TLS certificate SHA-256 fingerprint{}:",
        if rest.is_some() {
            " (the same self-signed certificate serves both endpoints)"
        } else {
            ""
        }
    ));
    lines.push(format!("    {fingerprint}"));
    if target.contains("<target-ip>") || rest.as_deref().is_some_and(|r| r.contains("<target-ip>"))
    {
        lines.push(
            "Replace <target-ip> with this computer's IP address on your network (run `ipconfig` on Windows or `ip addr` on Linux/macOS on my machine to find it).".to_string(),
        );
    }
    // Hostname alternative: only worth mentioning when the host is a name
    // (not an IP literal) and the primary form is not that hostname already.
    if let Some((host, port)) = split_authority(url) {
        let hostname_url = format!("wss://{host}:{port}");
        if host.parse::<std::net::IpAddr>().is_err()
            && host != "localhost"
            && hostname_url != target
        {
            lines.push(format!(
                "If your network resolves hostnames, {hostname_url} also works."
            ));
        }
    }
    lines.extend([
        String::new(),
        "STEP 1 — Connect and check the certificate".to_string(),
        "My computer's agent uses a self-signed TLS certificate. Connect over TLS with certificate-authority verification disabled, compute the SHA-256 hash of the peer certificate (DER form), and compare it to the expected fingerprint above. If it does not match, STOP: do not send the token, and tell me — the endpoint is not my machine.".to_string(),
        String::new(),
    ]);
    if rest.is_some() {
        lines.extend(rest_steps());
    } else {
        lines.extend(ws_steps());
    }
    if rest.is_some() {
        lines.push(String::new());
        lines.push(format!(
            "Alternative — WebSocket + JSON-RPC: the same agent also speaks JSON-RPC 2.0 over TLS WebSocket at {target} (one message per text frame, Bearer token on the upgrade; methods ping, list_displays, screenshot, mouse_move, mouse_click, mouse_double_click, mouse_drag, scroll, key, type_text). Full protocol: https://github.com/OddbeakerLLC/oddbeaker-rcc/blob/main/protocol/PROTOCOL.md — a complete Python 3 standard-library reference client: https://github.com/OddbeakerLLC/oddbeaker-rcc/blob/main/protocol/zero-install-client.py"
        ));
    }
    lines.push(String::new());
    lines.push(
        "Optional convenience: if the `rcc-cli` tool happens to already be available it can do all of this (pair with `rcc-cli setup --url` using the WebSocket endpoint above), and `rcc-cli mcp` exposes the same operations as an MCP (Model Context Protocol) server over stdio for MCP-capable agent frameworks. Neither is required and nothing needs to be installed.".to_string(),
    );
    lines.join("\n")
}

/// The REST-first STEP 2/3 block: the whole control surface in four plain
/// HTTPS endpoints.
fn rest_steps() -> Vec<String> {
    vec![
        "STEP 2 — Use the REST API (plain HTTPS + JSON)".to_string(),
        "- Auth: send the pairing token on every request as the header `Authorization: Bearer` followed by the token. A wrong or missing token is rejected with HTTP 401 before anything is processed.".to_string(),
        "- GET /ping → {\"version\":\"1.0\",\"agent\":\"rcc-agent\"}".to_string(),
        "- GET /displays → [{\"id\":0,\"x\":0,\"y\":0,\"width\":1366,\"height\":768,\"scale_factor\":1.0}]".to_string(),
        "- POST /screenshot — body {\"display\"?,\"region\"?{\"x\",\"y\",\"width\",\"height\"},\"quality\"?} → {\"display\",\"format\":\"jpeg\",\"width\",\"height\",\"scale_factor\",\"data_base64\"} — data_base64 holds the JPEG bytes".to_string(),
        "- POST /input — body is one operation, e.g. {\"method\":\"mouse_move\",\"params\":{\"x\":100,\"y\":200}} → its result ({} for the input operations). All operations (method → params):".to_string(),
        "    mouse_move {\"display\"?,\"x\",\"y\"}".to_string(),
        "    mouse_click {\"display\"?,\"x\"?,\"y\"?,\"button\":\"left\"|\"right\"|\"middle\",\"count\"?}".to_string(),
        "    mouse_double_click {\"display\"?,\"x\"?,\"y\"?}".to_string(),
        "    mouse_drag {\"display\"?,\"from\":{\"x\",\"y\"},\"to\":{\"x\",\"y\"},\"button\"?}".to_string(),
        "    scroll {\"display\"?,\"x\"?,\"y\"?,\"delta\",\"direction\":\"up\"|\"down\"|\"left\"|\"right\"}".to_string(),
        "    key {\"key\":\"Return\"|\"space\"|\"F1\"|…,\"modifiers\"?:[\"ctrl\",\"alt\",\"shift\",\"super\"],\"direction\"?:\"tap\"|\"press\"|\"release\"}".to_string(),
        "    type_text {\"text\":\"any text\"}".to_string(),
        "  A JSON array of these objects runs the operations in order and stops at the first error.".to_string(),
        "- Coordinates are absolute screen pixels within the given display (omit \"display\" for the primary one). Errors come back as an HTTP 4xx/5xx status with {\"error\":{\"code\":-32002,\"message\":\"...\"}} (JSON-RPC error codes; -32002 out of bounds, -32001 unknown display).".to_string(),
        String::new(),
        "STEP 3 — Verify, then control my computer".to_string(),
        "- GET /ping and confirm the reply reports version 1.0.".to_string(),
        "- GET /displays, then POST /screenshot: base64-decode data_base64 and look at the JPEG — that is my screen.".to_string(),
        "- POST /input to operate it as I ask.".to_string(),
    ]
}

/// The WebSocket-only STEP 2/3 block (zero-install JSON-RPC spec), used when
/// the agent serves no REST surface.
fn ws_steps() -> Vec<String> {
    vec![
        "STEP 2 — Speak the protocol (plain WebSocket + JSON-RPC; no libraries to install)".to_string(),
        "- Transport: WebSocket over TLS. One JSON-RPC 2.0 message per WebSocket text frame; request ids are integers, echoed in responses.".to_string(),
        "- Auth: send the pairing token on the WebSocket upgrade request as the HTTP header `Authorization: Bearer` followed by the pairing token above. A wrong or missing token is rejected with HTTP 401 before any command is processed.".to_string(),
        "- Methods (JSON-RPC method / params → result):".to_string(),
        "  - ping {} → {\"version\":\"1.0\",\"agent\":\"rcc-agent\"}".to_string(),
        "  - list_displays {} → [{\"id\":0,\"x\":0,\"y\":0,\"width\":1366,\"height\":768,\"scale_factor\":1.0}]".to_string(),
        "  - screenshot {\"display\"?,\"region\"?{\"x\",\"y\",\"width\",\"height\"},\"quality\"?} → {\"display\",\"format\":\"jpeg\",\"width\",\"height\",\"scale_factor\",\"data_base64\"} — data_base64 holds the JPEG bytes".to_string(),
        "  - mouse_move {\"display\",\"x\",\"y\"} → {}".to_string(),
        "  - mouse_click {\"display\"?,\"x\"?,\"y\"?,\"button\":\"left\"|\"right\"|\"middle\",\"count\"?} → {}".to_string(),
        "  - mouse_double_click {\"display\"?,\"x\"?,\"y\"?} → {}".to_string(),
        "  - mouse_drag {\"display\",\"from\":{\"x\",\"y\"},\"to\":{\"x\",\"y\"},\"button\"?} → {}".to_string(),
        "  - scroll {\"display\"?,\"x\"?,\"y\"?,\"delta\",\"direction\":\"up\"|\"down\"|\"left\"|\"right\"} → {}".to_string(),
        "  - key {\"key\":\"Return\"|\"space\"|\"F1\"|…,\"modifiers\"?:[\"ctrl\",\"alt\",\"shift\",\"super\"],\"direction\"?:\"tap\"|\"press\"|\"release\"} → {}".to_string(),
        "  - type_text {\"text\":\"any text\"} → {}".to_string(),
        "- Coordinates are absolute screen pixels within the given display (omit \"display\" for the primary one). Errors come back as JSON-RPC errors (e.g. -32002 out of bounds).".to_string(),
        "- A complete Python 3 standard-library reference client is at https://github.com/OddbeakerLLC/oddbeaker-rcc/blob/main/protocol/zero-install-client.py — fetch it if you can, otherwise write your own from the spec above; either way nothing is installed.".to_string(),
        String::new(),
        "STEP 3 — Verify, then control my computer".to_string(),
        "- Call ping and confirm the reply reports version 1.0.".to_string(),
        "- Call list_displays, then screenshot: save the JPEG and look at it — that is my screen.".to_string(),
        "- Use mouse_move, mouse_click, key and type_text to operate it as I ask.".to_string(),
    ]
}

fn main() -> eframe::Result<()> {
    // Windows: hold a named mutex for the process lifetime so the Inno Setup
    // installer (AppMutex=RCC-App-Mutex) can detect a running RCC and ask the
    // user to close it before upgrading/uninstalling. The handle is
    // intentionally never closed — the OS reclaims it at process exit.
    #[cfg(target_os = "windows")]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = "RCC-App-Mutex\0".encode_utf16().collect();
        let _mutex = unsafe { CreateMutexW(None, false, PCWSTR::from_raw(name.as_ptr())) };
        // Best-effort: a failure here only costs the installer its
        // "RCC is running" prompt, never app functionality.
    }

    let data_dir =
        rcc_transport::default_agent_data_dir().expect("no platform data directory available");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 580.0])
            .with_min_inner_size([420.0, 460.0])
            .with_icon(egui::IconData {
                width: 32,
                height: 32,
                rgba: tray::icon_rgba(TrayState::EnabledIdle),
            }),
        ..Default::default()
    };
    eframe::run_native(
        "RCC",
        options,
        Box::new(move |cc| {
            apply_style(&cc.egui_ctx);
            Ok(Box::new(RccApp::new(data_dir)))
        }),
    )
}

/// High-contrast dark theme. egui's defaults are mid-gray text (gray 140) on
/// near-black (gray 27) at 13 px — barely readable, which is exactly what the
/// operator flagged on Windows. Pin a near-white text color, larger font
/// sizes, and force the dark theme so a light-system-theme machine can never
/// pair bright text with a light background.
fn apply_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (egui::TextStyle::Heading, egui::FontId::proportional(22.0)),
            (egui::TextStyle::Body, egui::FontId::proportional(16.0)),
            (egui::TextStyle::Button, egui::FontId::proportional(16.0)),
            (egui::TextStyle::Monospace, egui::FontId::monospace(14.0)),
            (egui::TextStyle::Small, egui::FontId::proportional(13.0)),
        ]
        .into();
        let visuals = &mut style.visuals;
        visuals.override_text_color = Some(egui::Color32::from_rgb(232, 236, 241));
        // Slightly cooler panel background so bright text pops.
        visuals.panel_fill = egui::Color32::from_rgb(24, 27, 32);
        visuals.window_fill = egui::Color32::from_rgb(24, 27, 32);
    });
}

struct RccApp {
    data_dir: PathBuf,
    /// Selected control mode (the radio). Always the actually-applied state:
    /// Off = no agent, Local/Remote = agent listening on that mode's address.
    mode: ControlMode,
    /// Last non-Off mode (in-memory) so the tray enable re-selects it.
    last_listen: ControlMode,
    agent: Option<AgentHandle>,
    enabled: bool,
    reveal_token: bool,
    message: Option<String>,
    /// Whether `message` is an error (red) or an informational note (amber).
    message_is_error: bool,
    last_audit: Option<String>,
    last_refresh: Option<Instant>,
    tray: Option<Tray>,
    hide_on_close: bool,
    /// Whether this platform has launch-at-login support at all (drives UI).
    autostart_supported: bool,
    /// Current launch-at-login state (mirrors the OS setting).
    launch_at_login: bool,
}

impl RccApp {
    fn new(data_dir: PathBuf) -> Self {
        let tray = Tray::new();
        // Launch-at-login: read the OS state (the installer pre-sets it ON);
        // on platforms without support yet the toggle is hidden.
        let (autostart_supported, launch_at_login) = match autostart::is_enabled() {
            Ok(on) => (true, on),
            Err(autostart::AutostartError::Unsupported) => (false, false),
            Err(e) => {
                // Supported platform but the read failed — show the toggle
                // (unchecked) and surface the error if the user touches it.
                eprintln!("rcc-app: autostart state unavailable: {e}");
                (true, false)
            }
        };
        let mode = load_mode(&data_dir);
        let mut app = Self {
            data_dir,
            mode,
            last_listen: if mode == ControlMode::Off {
                ControlMode::Local
            } else {
                mode
            },
            agent: None,
            enabled: false,
            reveal_token: false,
            message: None,
            message_is_error: false,
            last_audit: None,
            last_refresh: None,
            hide_on_close: tray.is_some(),
            tray,
            autostart_supported,
            launch_at_login,
        };
        // Control starts in the persisted mode (first run: Local, i.e. the
        // historical loopback default) — the radio choice survives restarts.
        if mode != ControlMode::Off {
            app.start_agent_for_mode();
        }
        app
    }

    /// Record an informational status note (amber).
    fn note(&mut self, msg: impl Into<String>) {
        self.message = Some(msg.into());
        self.message_is_error = false;
    }

    /// Record an error message (red).
    fn fault(&mut self, msg: impl Into<String>) {
        self.message = Some(msg.into());
        self.message_is_error = true;
    }

    fn start_agent_for_mode(&mut self) {
        let Some(addr) = self.mode.listen_addr(DEFAULT_PORT) else {
            return;
        };
        match start_agent(AgentConfig {
            listen: addr,
            rest_listen: Some(rest_addr_for(addr)),
            data_dir: self.data_dir.clone(),
        }) {
            Ok(handle) => {
                self.agent = Some(handle);
                self.enabled = true;
                self.message = None;
                self.message_is_error = false;
            }
            Err(e) => {
                self.enabled = false;
                self.fault(describe_start_failure(addr, &e));
                // The radio always reflects the actually-applied state: a
                // failed start means nothing is listening, so fall back to
                // Off (persisted) — the user can reselect once the conflict
                // (e.g. another RCC instance) is gone.
                self.mode = ControlMode::Off;
                if let Err(e) = save_mode(&self.data_dir, self.mode) {
                    eprintln!("rcc-app: could not persist control mode: {e}");
                }
            }
        }
    }

    fn stop_agent(&mut self) {
        if let Some(mut agent) = self.agent.take() {
            agent.stop(); // closes active sessions immediately
        }
        self.enabled = false;
    }

    /// Apply a control-mode change from the radio or the tray: stop any
    /// running agent, persist the new mode, then start (or not) accordingly.
    fn apply_mode(&mut self, new_mode: ControlMode) {
        if new_mode == self.mode {
            return;
        }
        self.stop_agent();
        self.mode = new_mode;
        if new_mode != ControlMode::Off {
            self.last_listen = new_mode;
        }
        if let Err(e) = save_mode(&self.data_dir, new_mode) {
            eprintln!("rcc-app: could not persist control mode: {e}");
            self.note(format!("Could not save the control-mode choice: {e}"));
        }
        match new_mode {
            ControlMode::Off => {
                self.note("Control is off — this machine is not controllable.");
            }
            ControlMode::Local | ControlMode::Remote => self.start_agent_for_mode(),
        }
    }

    /// Tray enable/disable: on = re-select the last listening mode,
    /// off = Off. The radio in the window mirrors it.
    fn toggle(&mut self, on: bool) {
        if on {
            let target = if self.mode == ControlMode::Off {
                self.last_listen
            } else {
                self.mode
            };
            self.apply_mode(target);
        } else {
            self.apply_mode(ControlMode::Off);
        }
    }

    /// Apply a launch-at-login change from the window checkbox or the tray
    /// menu. On failure the state is left untouched and the error surfaces in
    /// the status message.
    fn set_autostart(&mut self, on: bool) {
        if on == self.launch_at_login {
            return;
        }
        match autostart::set_enabled(on) {
            Ok(()) => self.launch_at_login = on,
            Err(e) => self.fault(e.to_string()),
        }
    }

    fn regenerate(&mut self) {
        self.stop_agent();
        match regenerate_token(&self.data_dir) {
            Ok(_) => {
                self.start_agent_for_mode();
                self.note(
                    "New pairing token generated — connected clients must re-pair.".to_string(),
                );
            }
            Err(e) => {
                self.fault(format!("Token regeneration failed: {e}"));
            }
        }
    }

    fn export_bundle(&mut self) {
        let Some(agent) = &self.agent else {
            self.fault("Enable control first.");
            return;
        };
        let path = self.data_dir.join("handoff.json");
        match rcc_transport::write_private(
            &path,
            agent.handoff_bundle().to_json_pretty().as_bytes(),
        ) {
            Ok(()) => {
                self.note(format!(
                    "Handoff bundle written to {} (0600)",
                    path.display()
                ));
            }
            Err(e) => self.fault(format!("Bundle export failed: {e}")),
        }
    }

    fn consumer_snippet(&self) -> String {
        let Some(agent) = &self.agent else {
            return String::new();
        };
        format!(
            "url:              {}\npairing token:    {}\ncert fingerprint: {}",
            agent.url(),
            agent.token(),
            agent.fingerprint()
        )
    }

    fn refresh_status(&mut self) {
        let sessions = self.agent.as_ref().map_or(0, |a| a.session_count());
        self.last_audit = read_last_audit(&self.data_dir.join("audit.log"));
        if let Some(tray) = &mut self.tray {
            let state = if !self.enabled {
                TrayState::Disabled
            } else if sessions > 0 {
                TrayState::SessionActive
            } else {
                TrayState::EnabledIdle
            };
            tray.set_state(state);
        }
        if self.autostart_supported {
            if let Some(tray) = &mut self.tray {
                tray.set_autostart(self.launch_at_login);
            }
        }
        self.last_refresh = Some(Instant::now());
    }
}

impl eframe::App for RccApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Tray menu events.
        if let Some(action) = self.tray.as_mut().and_then(|t| t.poll()) {
            match action {
                TrayAction::Toggle(on) => self.toggle(on),
                TrayAction::Autostart(on) => self.set_autostart(on),
                TrayAction::CopyToken => {
                    if let Some(agent) = &self.agent {
                        ctx.copy_text(agent.token().to_string());
                        self.note("Pairing token copied to the clipboard.");
                    }
                }
                TrayAction::ShowWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayAction::Quit => {
                    self.stop_agent();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    // Cancel-close is armed while the tray exists; disarm for
                    // the real quit.
                    self.hide_on_close = false;
                }
            }
        }

        // Close-to-tray: the tray keeps the agent alive when the window is
        // closed; without a tray, closing quits (and stops) the agent.
        if ctx.input(|i| i.viewport().close_requested()) && self.hide_on_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        // Refresh status (session count, last audit event, tray state) at ~1 Hz.
        let refresh_due = self
            .last_refresh
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if refresh_due {
            self.refresh_status();
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        ui.heading("RCC — Remote Computer Control");
        ui.add_space(8.0);

        // Control-mode banner: a state display (the radio below is the
        // control) with state coloring (green = listening, neutral = off)
        // and white text for contrast.
        let (label, fill) = if self.enabled {
            let mode = match self.mode {
                ControlMode::Remote => "ENABLED — REMOTE",
                _ => "ENABLED — LOCAL",
            };
            (
                format!("⏻  Control: {mode}"),
                egui::Color32::from_rgb(25, 105, 55),
            )
        } else {
            (
                "⏻  Control: OFF".to_string(),
                egui::Color32::from_rgb(66, 70, 77),
            )
        };
        egui::Frame::new()
            .fill(fill)
            .inner_margin(egui::Margin::symmetric(12, 10))
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new(label)
                        .heading()
                        .color(egui::Color32::WHITE),
                );
            });
        ui.add_space(4.0);

        // Control mode radio: Off / Local / Remote. This is the control (and
        // the configurable listen address); the choice is persisted across
        // restarts.
        ui.label("Control mode:");
        let mut selected = self.mode;
        ui.horizontal(|ui| {
            ui.radio_value(&mut selected, ControlMode::Off, "Off");
            ui.radio_value(
                &mut selected,
                ControlMode::Local,
                "Local (this computer only)",
            );
            ui.radio_value(
                &mut selected,
                ControlMode::Remote,
                "Remote (other computers)",
            );
        });
        if selected != self.mode {
            self.apply_mode(selected);
        }
        if self.mode == ControlMode::Remote {
            ui.colored_label(
                egui::Color32::from_rgb(255, 138, 128),
                "Security warning: Remote mode listens on ALL network interfaces \
                 (0.0.0.0). Any computer on the network that obtains the pairing \
                 token can control this machine. Only use Remote on a network you \
                 trust, and regenerate the token if it may have leaked.",
            );
        } else if self.mode == ControlMode::Off {
            ui.label(
                "When off, no new connections are accepted and active sessions are closed immediately.",
            );
        }
        ui.add_space(8.0);

        // Launch-at-login (Windows: HKCU Run key; the installer pre-sets it ON).
        if self.autostart_supported {
            let before = self.launch_at_login;
            if ui
                .checkbox(
                    &mut self.launch_at_login,
                    "Launch at login (start RCC when you log in)",
                )
                .changed()
            {
                self.set_autostart(self.launch_at_login);
                if self.launch_at_login != before {
                    // Revert the checkbox if the OS call failed.
                    self.launch_at_login = before;
                }
            }
            ui.add_space(8.0);
        }

        // Status line.
        let sessions = self.agent.as_ref().map_or(0, |a| a.session_count());
        if self.enabled {
            let url = self.agent.as_ref().map_or(String::new(), |a| a.url());
            ui.label(format!(
                "Listening on {url} · {sessions} active session{}",
                if sessions == 1 { "" } else { "s" }
            ));
        } else {
            ui.label("Stopped — this machine is not controllable.");
        }
        if let Some(audit) = &self.last_audit {
            ui.label(format!("Last audit event: {audit}"));
        }
        if let Some(msg) = &self.message {
            ui.add_space(4.0);
            let color = if self.message_is_error {
                egui::Color32::from_rgb(255, 138, 128)
            } else {
                egui::Color32::from_rgb(255, 205, 120)
            };
            ui.colored_label(color, egui::RichText::new(msg.clone()));
        }
        ui.add_space(12.0);
        ui.separator();

        // "Connect from another computer": makes the app's role explicit —
        // this window is the *controlled* side. The target address is not
        // configured here at all; it lives on the controlling machine
        // (`rcc-cli setup` / `--url` / saved profiles). This panel shows the
        // address to use and the exact command to run over there.
        // Precomputed outside the closure (owned strings) so the copy button
        // can record a note without borrowing conflicts.
        let conn = self.agent.as_ref().map(|a| {
            let url = a.url();
            let lan_ip = local_lan_ip();
            (
                url.clone(),
                a.rest_url(),
                setup_command(&url),
                agent_prompt_text(
                    &url,
                    a.rest_url().as_deref(),
                    lan_ip.as_deref(),
                    a.token(),
                    a.fingerprint(),
                ),
            )
        });
        egui::CollapsingHeader::new("Connect from another computer")
            .default_open(true)
            .show(ui, |ui| {
                let Some((url, rest, setup, prompt)) = &conn else {
                    ui.label("Enable control to see this machine's address.");
                    return;
                };
                ui.label("This machine is controlled at:");
                ui.monospace(url);
                if let Some(rest) = rest {
                    ui.label("REST surface for AI agents (simplest):");
                    ui.monospace(rest);
                }
                ui.add_space(4.0);
                ui.label("On the computer that will do the controlling, run:");
                ui.monospace(setup);
                ui.label(
                    "…then paste the pairing token when prompted (Copy token below), or export \
                     the handoff bundle and run `rcc-cli setup --bundle <file>`.",
                );
                ui.add_space(4.0);
                // Ready-to-paste prompt for the user's AI agent: real
                // address, real token, real cert fingerprint.
                if ui.button("Copy prompt for your AI agent").clicked() {
                    ctx.copy_text(prompt.clone());
                    self.note(
                        "Agent prompt copied to the clipboard — paste it into your AI agent's chat.",
                    );
                }
                if self.mode == ControlMode::Local {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 205, 120),
                        "This address is loopback-only (127.0.0.1) — other computers cannot \
                         reach it. To allow control from another machine, switch the Control \
                         mode above to Remote (listens on all interfaces).",
                    );
                }
            });
        ui.add_space(8.0);

        // Pairing token panel.
        let token = self.agent.as_ref().map(|a| a.token().to_string());
        ui.collapsing("Pairing token", |ui| {
            let Some(token) = &token else {
                ui.label("Enable control to see the pairing token.");
                return;
            };
            let shown = if self.reveal_token {
                token.clone()
            } else {
                format!("{}{}", "•".repeat(12), &token[token.len().saturating_sub(4)..])
            };
            ui.horizontal(|ui| {
                ui.monospace(&shown);
                if ui.checkbox(&mut self.reveal_token, "reveal").changed() {
                    // Re-render immediately when toggling visibility.
                    ui.ctx().request_repaint();
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Copy token").clicked() {
                    ctx.copy_text(token.clone());
                    self.note("Pairing token copied to the clipboard.");
                }
                if ui.button("Copy consumer snippet").clicked() {
                    ctx.copy_text(self.consumer_snippet());
                    self.note("Consumer snippet copied to the clipboard.");
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Export handoff bundle…").clicked() {
                    self.export_bundle();
                }
                if ui.button("Regenerate token").clicked() {
                    self.regenerate();
                }
            });
            ui.label(
                "Hand the token (or bundle) to the AI agent framework that should control this machine. \
                 Regenerating instantly invalidates the old token.",
            );
        });

        ui.collapsing("About", |ui| {
            ui.label(format!("RCC app {}", env!("CARGO_PKG_VERSION")));
            ui.label(format!("Protocol {}", rcc_core::PROTOCOL_VERSION));
            ui.label("License: MIT");
            ui.label("Repository: github.com/OddbeakerLLC/oddbeaker-rcc");
            ui.label(
                "This build is unsigned. Data dir + audit log: ".to_string()
                    + &self.data_dir.display().to_string(),
            );
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Leaving the app stops control entirely (no headless leftovers).
        self.stop_agent();
    }
}

/// Human-friendly explanation for a failed agent start. The overwhelmingly
/// common failure is the listen port already bound — typically a second RCC
/// instance (or a headless `rcc-agent`) — which otherwise surfaces as a raw
/// OS bind error ("os error 10048" on Windows). When a bind-shaped error
/// occurs, probe the port: if another rcc-agent answers, say so plainly.
fn describe_start_failure(listen: std::net::SocketAddr, err: &str) -> String {
    let bind_shaped = err.contains("bind")
        || err.contains("already in use")
        || err.contains("Only one usage of each socket address");
    if bind_shaped && probe_for_agent(listen) {
        return format!(
            "Another RCC agent is already running on this machine (port {} is in use), \
             so control stays off here. Quit the other RCC (tray icon → Quit), \
             then reselect the control mode in this window to take over.",
            listen.port()
        );
    }
    format!("Could not start control: {err}")
}

/// Synchronously probe `listen` for a live rcc-agent (TLS + unauthenticated
/// upgrade; the protocol 401 identifies an rcc-agent). Runs a throwaway
/// current-thread tokio runtime; bounded by a short timeout so a foreign
/// service squatting on the port cannot hang the UI for long.
fn probe_for_agent(listen: std::net::SocketAddr) -> bool {
    let url = format!("wss://{listen}");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else {
        return false;
    };
    runtime.block_on(async move {
        matches!(
            rcc_transport::client::probe_agent(&url, std::time::Duration::from_secs(2)).await,
            Ok(rcc_transport::client::Probe::Agent { .. })
        )
    })
}

/// The exact command the controlling machine runs to pair with this one.
fn setup_command(url: &str) -> String {
    format!("rcc-cli setup --url {url}")
}

/// Last audit-log entry as a short human string (`ts method`), or None.
fn read_last_audit(path: &std::path::Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let last = content.lines().next_back()?;
    let value: serde_json::Value = serde_json::from_str(last).ok()?;
    let ts = value.get("ts")?.as_str()?.to_string();
    let method = value.get("method")?.as_str()?.to_string();
    let outcome = if value.get("ok")?.as_bool()? {
        ""
    } else {
        " (error)"
    };
    Some(format!("{ts} {method}{outcome}"))
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Grab a free loopback port (bind + drop; tiny race window is fine).
    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind ephemeral")
            .local_addr()
            .expect("local addr")
            .port()
    }

    #[test]
    fn setup_command_embeds_the_url() {
        assert_eq!(
            setup_command("wss://192.168.40.53:9381"),
            "rcc-cli setup --url wss://192.168.40.53:9381"
        );
    }

    #[test]
    fn control_mode_listen_addresses() {
        assert_eq!(ControlMode::Off.listen_addr(DEFAULT_PORT), None);
        assert_eq!(
            ControlMode::Local.listen_addr(DEFAULT_PORT),
            "127.0.0.1:9381".parse().ok()
        );
        assert_eq!(
            ControlMode::Remote.listen_addr(DEFAULT_PORT),
            "0.0.0.0:9381".parse().ok()
        );
    }

    #[test]
    fn control_mode_roundtrip_and_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "rcc-app-mode-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        // Missing file → Local (the historical default).
        assert_eq!(load_mode(&dir), ControlMode::Local);
        // Roundtrip all three modes.
        for mode in [ControlMode::Off, ControlMode::Local, ControlMode::Remote] {
            save_mode(&dir, mode).expect("save");
            assert_eq!(load_mode(&dir), mode);
        }
        // Garbage file → Local.
        std::fs::write(gui_config_path(&dir), "not json at all").expect("write");
        assert_eq!(load_mode(&dir), ControlMode::Local);
        // Unknown value → Local.
        std::fs::write(gui_config_path(&dir), "{\"control_mode\": \"sideways\"}").expect("write");
        assert_eq!(load_mode(&dir), ControlMode::Local);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn agent_prompt_carries_the_real_address_token_and_fingerprint() {
        let prompt = agent_prompt_text(
            "wss://oddbaker-03:9381",
            Some("https://oddbaker-03:9382"),
            Some("192.168.40.53"),
            "abc123token",
            "aabbccddeeff00112233445566778899aabbccddeeff112233445566778899aa",
        );
        // REST-first: the LAN-IP REST endpoint is the primary target and the
        // prompt explicitly says nothing needs to be installed.
        assert!(
            prompt.contains("- REST endpoint (use this one): https://192.168.40.53:9382"),
            "{prompt}"
        );
        assert!(
            prompt.contains("- WebSocket endpoint (alternative): wss://192.168.40.53:9381"),
            "{prompt}"
        );
        assert!(prompt.contains("no libraries to install"), "{prompt}");
        assert!(prompt.contains("abc123token"), "{prompt}");
        assert!(
            prompt.contains("aabbccddeeff00112233445566778899aabbccddeeff112233445566778899aa"),
            "{prompt}"
        );
        // No placeholders left behind when the LAN IP is known.
        assert!(!prompt.contains('<'), "{prompt}");
        assert!(!prompt.contains('>'), "{prompt}");
        // The hostname form is offered as an optional alternative.
        assert!(
            prompt.contains("wss://oddbaker-03:9381 also works"),
            "{prompt}"
        );
        // The REST surface is spelled out: auth header, endpoints, and the
        // operation shapes an agent needs to drive the machine.
        assert!(prompt.contains("Authorization: Bearer"), "{prompt}");
        for endpoint in [
            "GET /ping",
            "GET /displays",
            "POST /screenshot",
            "POST /input",
        ] {
            assert!(prompt.contains(endpoint), "missing {endpoint} in {prompt}");
        }
        for method in [
            "mouse_move",
            "mouse_click",
            "mouse_double_click",
            "mouse_drag",
            "scroll",
            "key",
            "type_text",
        ] {
            assert!(prompt.contains(method), "missing {method} in {prompt}");
        }
        assert!(prompt.contains("data_base64"), "{prompt}");
        // The WebSocket protocol stays available as the documented
        // alternative, with the full spec one link away.
        assert!(
            prompt.contains("Alternative — WebSocket + JSON-RPC"),
            "{prompt}"
        );
        assert!(prompt.contains("PROTOCOL.md"), "{prompt}");
        assert!(prompt.contains("zero-install-client.py"), "{prompt}");
        // MCP is mentioned as an optional path.
        assert!(prompt.contains("rcc-cli mcp"), "{prompt}");
        // rcc-cli is optional, not an install step.
        assert!(prompt.contains("nothing needs to be installed"), "{prompt}");
        assert!(!prompt.contains("install it first"), "{prompt}");
        // Steps appear in order: connect+fingerprint → REST API → control.
        let step1 = prompt.find("STEP 1").expect("step 1");
        let step2 = prompt.find("STEP 2").expect("step 2");
        let step3 = prompt.find("STEP 3").expect("step 3");
        assert!(step1 < step2 && step2 < step3, "{prompt}");
        assert!(prompt.find("abc123token").unwrap() < step1, "{prompt}");
        assert!(prompt.find("aabbccddeeff").unwrap() < step1, "{prompt}");
        // TOFU posture stays: fingerprint compared before the token is sent,
        // stop on mismatch.
        assert!(prompt.contains("does not match, STOP"), "{prompt}");
        assert!(prompt.contains("do not send the token"), "{prompt}");
        // Secret-handling note present.
        assert!(prompt.contains("never print, log, or share"), "{prompt}");
    }

    #[test]
    fn agent_prompt_without_a_lan_ip_uses_a_substitutable_placeholder() {
        let prompt = agent_prompt_text(
            "wss://oddbaker-03:9381",
            Some("https://oddbaker-03:9382"),
            None,
            "abc123token",
            "aabbcc",
        );
        assert!(
            prompt.contains("- REST endpoint (use this one): https://<target-ip>:9382"),
            "{prompt}"
        );
        assert!(
            prompt.contains("- WebSocket endpoint (alternative): wss://<target-ip>:9381"),
            "{prompt}"
        );
        assert!(
            prompt.contains("Replace <target-ip> with this computer's IP address"),
            "{prompt}"
        );
        // The hostname form is still offered as an alternative.
        assert!(
            prompt.contains("wss://oddbaker-03:9381 also works"),
            "{prompt}"
        );
    }

    #[test]
    fn agent_prompt_keeps_a_loopback_url_unchanged() {
        let prompt = agent_prompt_text(
            "wss://127.0.0.1:9381",
            Some("https://127.0.0.1:9382"),
            Some("192.168.40.53"),
            "abc123token",
            "aabbcc",
        );
        assert!(
            prompt.contains("- REST endpoint (use this one): https://127.0.0.1:9382"),
            "{prompt}"
        );
        assert!(
            prompt.contains("- WebSocket endpoint (alternative): wss://127.0.0.1:9381"),
            "{prompt}"
        );
        assert!(!prompt.contains("<target-ip>"), "{prompt}");
    }

    #[test]
    fn agent_prompt_without_rest_keeps_the_full_websocket_spec() {
        let prompt = agent_prompt_text(
            "wss://oddbaker-03:9381",
            None,
            Some("192.168.40.53"),
            "abc123token",
            "aabbcc",
        );
        assert!(
            prompt.contains("- WebSocket endpoint: wss://192.168.40.53:9381"),
            "{prompt}"
        );
        assert!(!prompt.contains("REST endpoint"), "{prompt}");
        assert!(prompt.contains("STEP 2 — Speak the protocol"), "{prompt}");
        assert!(prompt.contains("list_displays"), "{prompt}");
        assert!(prompt.contains("zero-install-client.py"), "{prompt}");
    }

    #[test]
    fn prompt_target_url_prefers_the_lan_ip_and_passes_loopback_through() {
        assert_eq!(
            prompt_target_url("wss://oddbaker-03:9381", Some("10.0.0.5")),
            "wss://10.0.0.5:9381"
        );
        assert_eq!(
            prompt_target_url("wss://oddbaker-03:9381", None),
            "wss://<target-ip>:9381"
        );
        assert_eq!(
            prompt_target_url("wss://127.0.0.1:9381", Some("10.0.0.5")),
            "wss://127.0.0.1:9381"
        );
        // An IP-based URL stays as-is (no hostname note needed downstream).
        assert_eq!(
            prompt_target_url("wss://192.168.40.53:9381", Some("192.168.40.53")),
            "wss://192.168.40.53:9381"
        );
        // Unparseable URLs pass through untouched.
        assert_eq!(
            prompt_target_url("wss://weird", Some("10.0.0.5")),
            "wss://weird"
        );
    }

    #[test]
    fn non_bind_failure_is_reported_verbatim() {
        let msg = describe_start_failure(
            "127.0.0.1:9381".parse().unwrap(),
            "create data dir: permission denied",
        );
        assert!(msg.contains("Could not start control"));
        assert!(msg.contains("permission denied"));
    }

    #[test]
    fn bind_failure_with_no_agent_still_shows_the_raw_error() {
        let port = free_port();
        let msg = describe_start_failure(
            format!("127.0.0.1:{port}").parse().unwrap(),
            &format!("bind 127.0.0.1:{port}: Only one usage of each socket address is normally permitted. (os error 10048)"),
        );
        assert!(msg.contains("Could not start control"));
        assert!(msg.contains("os error 10048"));
    }

    #[test]
    fn bind_failure_with_a_live_agent_gets_the_friendly_message() {
        let port = free_port();
        let dir = std::env::temp_dir().join(format!("rcc-app-probe-test-{}", std::process::id()));
        let mut handle = start_agent(AgentConfig {
            listen: format!("127.0.0.1:{port}").parse().unwrap(),
            rest_listen: None,
            data_dir: dir,
        })
        .expect("agent starts");
        let msg = describe_start_failure(
            format!("127.0.0.1:{port}").parse().unwrap(),
            &format!("bind 127.0.0.1:{port}: Only one usage of each socket address is normally permitted. (os error 10048)"),
        );
        handle.stop();
        assert!(
            msg.contains("Another RCC agent is already running"),
            "{msg}"
        );
        assert!(!msg.contains("os error"), "{msg}");
    }
}
