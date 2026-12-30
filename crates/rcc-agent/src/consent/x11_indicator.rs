//! Linux/X11 consent indicator: a small override-redirect red banner in the
//! top-right corner of every screen, mapped while a remote session is active
//! and unmapped otherwise. Override-redirect keeps it above normal windows
//! without window-manager cooperation; it is not a tray icon (that needs a
//! system-tray protocol) but it is always visible on the desktop.
//!
//! The banner is a solid red bar (background pixel — guaranteed to repaint on
//! every expose) with a best-effort label drawn once per activation via the
//! core `fixed` font. No events are selected, so the connection never queues
//! anything the indicator loop would have to drain.

use std::sync::Mutex;

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt, CreateGCAux, CreateWindowAux, MapState, PropMode, StackMode, Window,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as WrapperConnectionExt;

use super::ConsentIndicator;

/// Banner geometry: size in px and margin from the top-right screen corner.
const BANNER_WIDTH: u16 = 160;
const BANNER_HEIGHT: u16 = 28;
const MARGIN: u16 = 8;
/// Red (0xRRGGBB) — the conventional "remote control active" color.
const RED: u32 = 0xd0_20_20;
const LABEL: &[u8] = b"RCC REMOTE ACTIVE";
/// WM_CLASS of the banner windows (used by tests/automation to find them).
pub const BANNER_CLASS: &[u8] = b"rcc-consent";

pub struct X11Indicator {
    conn: RustConnection,
    /// One banner window per screen (multi-monitor: every screen gets one).
    banners: Vec<Window>,
    /// (gc, font) for the label, created lazily; label drawing is best-effort.
    label: Mutex<Option<(u32, u32)>>,
}

impl X11Indicator {
    /// Connect to the X server and create (still unmapped) banner windows.
    pub fn new() -> Result<Self, String> {
        let (conn, _screen_idx) = x11rb::connect(None).map_err(|e| format!("X11 connect: {e}"))?;
        let mut banners = Vec::new();
        for screen in conn.setup().roots.iter() {
            let win = conn.generate_id().map_err(|e| format!("xid: {e}"))?;
            let x = screen.width_in_pixels.saturating_sub(BANNER_WIDTH + MARGIN);
            conn.create_window(
                x11rb::COPY_FROM_PARENT as u8, // depth
                win,
                screen.root,
                x as i16,
                MARGIN as i16,
                BANNER_WIDTH,
                BANNER_HEIGHT,
                0, // border width
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT, // visual
                &CreateWindowAux::new()
                    .background_pixel(RED)
                    .override_redirect(1),
            )
            .map_err(|e| format!("create_window: {e}"))?;
            let class = BANNER_CLASS.iter().copied().chain([0]).collect::<Vec<u8>>();
            conn.change_property8(
                PropMode::REPLACE,
                win,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                &class,
            )
            .map_err(|e| format!("wm_class: {e}"))?;
            let name = b"RCC remote control active\0".to_vec();
            conn.change_property8(
                PropMode::REPLACE,
                win,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                &name,
            )
            .map_err(|e| format!("wm_name: {e}"))?;
            banners.push(win);
        }
        conn.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(Self {
            conn,
            banners,
            label: Mutex::new(None),
        })
    }

    fn draw_label(&self, win: Window) {
        let Ok(mut guard) = self.label.lock() else {
            return;
        };
        let (gc, _font) = match *guard {
            Some(pair) => pair,
            None => {
                let Some(gc) = self.conn.generate_id().ok() else {
                    return;
                };
                let Some(font) = self.conn.generate_id().ok() else {
                    return;
                };
                if self
                    .conn
                    .create_gc(
                        gc,
                        self.conn.setup().roots[0].root,
                        &CreateGCAux::new().foreground(0xff_ff_ff).font(font),
                    )
                    .is_err()
                {
                    return;
                }
                if self.conn.open_font(font, b"fixed").is_err() {
                    return;
                }
                *guard = Some((gc, font));
                (gc, font)
            }
        };
        let _ = self
            .conn
            .image_text8(win, gc, 8, (BANNER_HEIGHT / 2 + 4) as i16, LABEL);
        let _ = self.conn.flush();
    }
}

impl ConsentIndicator for X11Indicator {
    fn set_active(&self, active: bool) {
        for &win in &self.banners {
            if active {
                // Map + raise; per-window errors are ignored (a screen may have
                // gone away since startup — the others still show the banner).
                let _ = self.conn.map_window(win);
                let _ = self.conn.configure_window(
                    win,
                    &x11rb::protocol::xproto::ConfigureWindowAux::new()
                        .stack_mode(StackMode::ABOVE),
                );
                self.draw_label(win);
            } else {
                let _ = self.conn.unmap_window(win);
            }
        }
        let _ = self.conn.flush();
    }
}

impl Drop for X11Indicator {
    fn drop(&mut self) {
        for &win in &self.banners {
            let _ = self.conn.destroy_window(win);
        }
        let _ = self.conn.flush();
    }
}

/// Map state of a window (test helper: `VIEWABLE` when the banner is shown).
pub fn map_state(conn: &RustConnection, win: Window) -> Result<MapState, String> {
    let reply = conn
        .get_window_attributes(win)
        .map_err(|e| format!("get_window_attributes: {e}"))?
        .reply()
        .map_err(|e| format!("get_window_attributes reply: {e}"))?;
    Ok(reply.map_state)
}
