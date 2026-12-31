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

mod tray;

fn main() -> eframe::Result<()> {
    let data_dir =
        rcc_transport::default_agent_data_dir().expect("no platform data directory available");
    let listen: std::net::SocketAddr = "127.0.0.1:9381".parse().expect("default listen addr");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([460.0, 480.0])
            .with_min_inner_size([380.0, 380.0])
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
        Box::new(move |_cc| Ok(Box::new(RccApp::new(data_dir, listen)))),
    )
}

struct RccApp {
    data_dir: PathBuf,
    listen: std::net::SocketAddr,
    agent: Option<AgentHandle>,
    enabled: bool,
    reveal_token: bool,
    message: Option<String>,
    last_audit: Option<String>,
    last_refresh: Option<Instant>,
    tray: Option<Tray>,
    hide_on_close: bool,
}

impl RccApp {
    fn new(data_dir: PathBuf, listen: std::net::SocketAddr) -> Self {
        let tray = Tray::new();
        let mut app = Self {
            data_dir,
            listen,
            agent: None,
            enabled: false,
            reveal_token: false,
            message: None,
            last_audit: None,
            last_refresh: None,
            hide_on_close: tray.is_some(),
            tray,
        };
        // Control starts ON: the point of the app is remote control, and the
        // operator decision is autostart-after-install ON (same posture).
        app.enable();
        app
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
            }
            Err(e) => {
                self.enabled = false;
                self.message = Some(format!("Could not start control: {e}"));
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

    fn regenerate(&mut self) {
        self.disable();
        match regenerate_token(&self.data_dir) {
            Ok(_) => {
                self.enable();
                self.message = Some(
                    "New pairing token generated — connected clients must re-pair.".to_string(),
                );
            }
            Err(e) => {
                self.message = Some(format!("Token regeneration failed: {e}"));
            }
        }
    }

    fn export_bundle(&mut self) {
        let Some(agent) = &self.agent else {
            self.message = Some("Enable control first.".to_string());
            return;
        };
        let path = self.data_dir.join("handoff.json");
        match rcc_transport::write_private(
            &path,
            agent.handoff_bundle().to_json_pretty().as_bytes(),
        ) {
            Ok(()) => {
                self.message = Some(format!(
                    "Handoff bundle written to {} (0600)",
                    path.display()
                ));
            }
            Err(e) => self.message = Some(format!("Bundle export failed: {e}")),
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
                TrayAction::CopyToken => {
                    if let Some(agent) = &self.agent {
                        ctx.copy_text(agent.token().to_string());
                        self.message = Some("Pairing token copied to the clipboard.".to_string());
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

        // Control toggle.
        let toggle = ui.add(
            egui::Button::new(
                if self.enabled {
                    egui::RichText::new("⏻  Control: ENABLED")
                        .heading()
                        .color(egui::Color32::from_rgb(46, 160, 67))
                } else {
                    egui::RichText::new("⏻  Control: DISABLED")
                        .heading()
                        .color(egui::Color32::from_rgb(160, 160, 160))
                }
                .heading(),
            )
            .min_size(egui::vec2(ui.available_width(), 44.0)),
        );
        if toggle.clicked() {
            self.toggle(!self.enabled);
        }
        ui.label(
            "When disabled, no new connections are accepted and active sessions are closed immediately.",
        );
        ui.add_space(8.0);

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
            ui.colored_label(egui::Color32::from_rgb(230, 170, 60), msg);
        }
        ui.add_space(12.0);
        ui.separator();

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
                    self.message = Some("Pairing token copied to the clipboard.".to_string());
                }
                if ui.button("Copy consumer snippet").clicked() {
                    ctx.copy_text(self.consumer_snippet());
                    self.message = Some("Consumer snippet copied to the clipboard.".to_string());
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
