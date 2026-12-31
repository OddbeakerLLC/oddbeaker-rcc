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
    let listen: std::net::SocketAddr = "127.0.0.1:9381".parse().expect("default listen addr");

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
            Ok(Box::new(RccApp::new(data_dir, listen)))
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
    listen: std::net::SocketAddr,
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
    fn new(data_dir: PathBuf, listen: std::net::SocketAddr) -> Self {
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
        let mut app = Self {
            data_dir,
            listen,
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
        // Control starts ON: the point of the app is remote control, and the
        // operator decision is autostart-after-install ON (same posture).
        app.enable();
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

    fn enable(&mut self) {
        match start_agent(AgentConfig {
            listen: self.listen,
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
                self.fault(describe_start_failure(self.listen, &e));
            }
        }
    }

    fn disable(&mut self) {
        if let Some(mut agent) = self.agent.take() {
            agent.stop(); // closes active sessions immediately
        }
        self.enabled = false;
    }

    fn toggle(&mut self, on: bool) {
        if on == self.enabled {
            return;
        }
        if on {
            self.enable();
        } else {
            self.disable();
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
        self.disable();
        match regenerate_token(&self.data_dir) {
            Ok(_) => {
                self.enable();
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
                    self.disable();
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

        // Control toggle: a full-width status banner with state coloring
        // (green = enabled, neutral = disabled) and white text for contrast.
        let (label, fill) = if self.enabled {
            ("⏻  Control: ENABLED", egui::Color32::from_rgb(25, 105, 55))
        } else {
            ("⏻  Control: DISABLED", egui::Color32::from_rgb(66, 70, 77))
        };
        let toggle = ui.add(
            egui::Button::new(
                egui::RichText::new(label)
                    .heading()
                    .color(egui::Color32::WHITE),
            )
            .fill(fill)
            .min_size(egui::vec2(ui.available_width(), 48.0)),
        );
        if toggle.clicked() {
            self.toggle(!self.enabled);
        }
        ui.label(
            "When disabled, no new connections are accepted and active sessions are closed immediately.",
        );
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
        egui::CollapsingHeader::new("Connect from another computer")
            .default_open(true)
            .show(ui, |ui| {
                let Some(agent) = &self.agent else {
                    ui.label("Enable control to see this machine's address.");
                    return;
                };
                let url = agent.url();
                ui.label("This machine is controlled at:");
                ui.monospace(&url);
                ui.add_space(4.0);
                ui.label("On the computer that will do the controlling, run:");
                ui.monospace(setup_command(&url));
                ui.label(
                    "…then paste the pairing token when prompted (Copy token below), or export \
                     the handoff bundle and run `rcc-cli setup --bundle <file>`.",
                );
                if self.listen.ip().is_loopback() {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 205, 120),
                        "This address is loopback-only (127.0.0.1) — other computers cannot \
                         reach it. For control over the network, run the headless agent with a \
                         wider listen address (rcc-agent --listen 0.0.0.0:9381); the GUI app \
                         listens on loopback only.",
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
        self.disable();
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
             then press the toggle in this window to take over.",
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
