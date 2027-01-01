//! Tray icon + menu for the RCC desktop app (the `tray-icon` crate, the same
//! crate Tauri uses). The tray mirrors the window controls — enable/disable
//! toggle, copy token, regenerate token, export the handoff bundle, open the
//! window, quit — and its icon doubles as a
//! compact status surface: green = control enabled and idle, red = remote
//! session active, gray = control disabled.
//!
//! Linux backend is `ksni` (StatusNotifierItem over DBus, pure Rust — no GTK);
//! Windows and macOS use tray-icon's native backends. Menu events are polled
//! from the GUI event loop (`poll()`), never from a background thread.

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// What the user clicked in the tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// The enable/disable item was toggled to this state.
    Toggle(bool),
    /// The "Launch at login" item was toggled to this state.
    Autostart(bool),
    CopyToken,
    /// "Regenerate token" — mint a new pairing token (old one dies).
    RegenerateToken,
    /// "Export handoff bundle…" — write the 0600 handoff.json.
    ExportBundle,
    ShowWindow,
    Quit,
}

/// Tray icon state (drives the icon color + tooltip).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    Disabled,
    EnabledIdle,
    SessionActive,
}

pub struct Tray {
    _tray: TrayIcon,
    toggle: CheckMenuItem,
    autostart: CheckMenuItem,
    id_copy: MenuId,
    id_regenerate: MenuId,
    id_export: MenuId,
    id_show: MenuId,
    id_quit: MenuId,
    last_state: Option<TrayState>,
    last_autostart: Option<bool>,
}

impl Tray {
    /// Build the tray icon + menu. Returns `None` when no tray is available
    /// (headless session, no StatusNotifierHost) — the window then keeps
    /// working standalone and closing it quits the app.
    pub fn new() -> Option<Tray> {
        let toggle = CheckMenuItem::new("Control enabled", true, true, None);
        let autostart = CheckMenuItem::new("Launch at login", true, false, None);
        let copy = MenuItem::new("Copy pairing token", true, None);
        let regenerate = MenuItem::new("Regenerate token", true, None);
        let export = MenuItem::new("Export handoff bundle…", true, None);
        let show = MenuItem::new("Open RCC window", true, None);
        let quit = MenuItem::new("Quit", true, None);

        let id_copy = copy.id().clone();
        let id_regenerate = regenerate.id().clone();
        let id_export = export.id().clone();
        let id_show = show.id().clone();
        let id_quit = quit.id().clone();

        let menu = Menu::new();
        menu.append(&toggle).ok()?;
        menu.append(&autostart).ok()?;
        menu.append(&copy).ok()?;
        menu.append(&regenerate).ok()?;
        menu.append(&export).ok()?;
        menu.append(&show).ok()?;
        menu.append(&quit).ok()?;

        let icon = Icon::from_rgba(icon_rgba(TrayState::EnabledIdle), 32, 32).ok()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_tooltip("RCC — control enabled")
            .build()
            .ok()?;
        Some(Tray {
            _tray: tray,
            toggle,
            autostart,
            id_copy,
            id_regenerate,
            id_export,
            id_show,
            id_quit,
            last_state: None,
            last_autostart: None,
        })
    }

    /// Drain pending menu events (call once per GUI frame).
    pub fn poll(&mut self) -> Option<TrayAction> {
        let receiver = MenuEvent::receiver();
        while let Ok(event) = receiver.try_recv() {
            let action = if event.id == self.toggle.id() {
                TrayAction::Toggle(self.toggle.is_checked())
            } else if event.id == self.autostart.id() {
                TrayAction::Autostart(self.autostart.is_checked())
            } else if event.id == self.id_copy {
                TrayAction::CopyToken
            } else if event.id == self.id_regenerate {
                TrayAction::RegenerateToken
            } else if event.id == self.id_export {
                TrayAction::ExportBundle
            } else if event.id == self.id_show {
                TrayAction::ShowWindow
            } else if event.id == self.id_quit {
                TrayAction::Quit
            } else {
                continue;
            };
            return Some(action);
        }
        None
    }

    /// Reflect app state in the icon color, tooltip and toggle checkmark.
    pub fn set_state(&mut self, state: TrayState) {
        if self.last_state == Some(state) {
            return;
        }
        self.last_state = Some(state);
        self.toggle.set_checked(state != TrayState::Disabled);
        let tooltip = match state {
            TrayState::Disabled => "RCC — control disabled".to_string(),
            TrayState::EnabledIdle => "RCC — control enabled, no active sessions".to_string(),
            TrayState::SessionActive => "RCC — remote session active".to_string(),
        };
        if let Ok(icon) = Icon::from_rgba(icon_rgba(state), 32, 32) {
            let _ = self._tray.set_icon(Some(icon));
        }
        let _ = self._tray.set_tooltip(Some(tooltip));
    }

    /// Reflect the launch-at-login checkbox (only when it actually changed, so
    /// we never fight a menu the user currently has open).
    pub fn set_autostart(&mut self, on: bool) {
        if self.last_autostart == Some(on) {
            return;
        }
        self.last_autostart = Some(on);
        self.autostart.set_checked(on);
    }
}

/// 32x32 RGBA disc in the state color (no image assets needed).
pub fn icon_rgba(state: TrayState) -> Vec<u8> {
    let (r, g, b) = match state {
        TrayState::Disabled => (130u8, 130u8, 130u8),
        TrayState::EnabledIdle => (46u8, 160u8, 67u8),
        TrayState::SessionActive => (218u8, 54u8, 51u8),
    };
    let size = 32usize;
    let center = (size as f32 - 1.0) / 2.0;
    let radius = 12.5f32;
    let mut rgba = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= radius - 1.5 {
                rgba.extend_from_slice(&[r, g, b, 255]);
            } else if dist <= radius {
                // Dark rim so the disc reads on light and dark panels.
                rgba.extend_from_slice(&[r / 2, g / 2, b / 2, 255]);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_rgba_is_32x32_opaque_disc() {
        for state in [
            TrayState::Disabled,
            TrayState::EnabledIdle,
            TrayState::SessionActive,
        ] {
            let rgba = icon_rgba(state);
            assert_eq!(rgba.len(), 32 * 32 * 4);
            // Center pixel is fully opaque and colored.
            let center = (16 * 32 + 16) * 4;
            assert_eq!(rgba[center + 3], 255);
            assert_ne!(rgba[center], 0);
            // Corner pixel is fully transparent.
            assert_eq!(rgba[3], 0);
        }
        // States differ in color (compare the opaque center pixel).
        let center = (16 * 32 + 16) * 4;
        assert_ne!(
            icon_rgba(TrayState::Disabled)[center],
            icon_rgba(TrayState::EnabledIdle)[center]
        );
    }
}
