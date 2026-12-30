//! Windows consent indicator: a topmost, frameless red banner window in the
//! top-right corner of the primary screen, shown while a remote session is
//! active and hidden otherwise. It is not a tray icon (that needs a message
//! loop with Shell_NotifyIcon and an icon resource) but it is always visible
//! and cannot be activated/focused (WS_EX_NOACTIVATE), so it never steals
//! input from the operator.
//!
//! The window is owned by a dedicated thread with its own message pump; the
//! indicator API just sends show/hide over a channel. The class background
//! brush is red, so DefWindowProc's default paint fills the banner — no
//! custom painting code.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetSystemMetrics, PeekMessageW,
    RegisterClassW, SetWindowPos, ShowWindow, TranslateMessage, HWND_TOPMOST, MSG, PM_REMOVE,
    SM_CXSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::ConsentIndicator;

/// Banner geometry and color (COLORREF is 0x00BBGGRR).
const BANNER_WIDTH: i32 = 200;
const BANNER_HEIGHT: i32 = 32;
const MARGIN: i32 = 8;
const RED: COLORREF = COLORREF(0x00_00_00_d0);
/// How long the pump waits between channel polls (also the message-pump cadence).
const PUMP_TICK: Duration = Duration::from_millis(100);

pub struct WindowsIndicator {
    tx: Sender<bool>,
}

impl WindowsIndicator {
    /// Spawn the banner thread. Fails only if the thread cannot be spawned;
    /// window creation problems degrade to "no banner" inside the thread.
    pub fn new() -> Result<Self, String> {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        std::thread::Builder::new()
            .name("rcc-consent".to_string())
            .spawn(move || indicator_thread(rx))
            .map_err(|e| format!("spawn indicator thread: {e}"))?;
        Ok(Self { tx })
    }
}

impl ConsentIndicator for WindowsIndicator {
    fn set_active(&self, active: bool) {
        // A dead indicator thread must not take the daemon down.
        let _ = self.tx.send(active);
    }
}

/// Default window procedure (extern "system" wrapper around `DefWindowProcW`).
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: plain delegation to the OS default handler.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn indicator_thread(rx: Receiver<bool>) {
    // SAFETY: classic Win32 window-class/window creation; all calls are on the
    // thread that owns the window and use no shared mutable state.
    unsafe {
        let class_name = w!("rcc-consent");
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: class_name,
            hbrBackground: CreateSolidBrush(RED),
            hInstance: GetModuleHandleW(None)
                .map(Into::into)
                .unwrap_or(HINSTANCE(std::ptr::null_mut())),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return;
        }
        let mut hwnd: Option<HWND> = None;
        let mut msg = MSG::default();
        loop {
            match rx.recv_timeout(PUMP_TICK) {
                Ok(true) => {
                    if hwnd.is_none() {
                        hwnd = create_banner(class_name);
                    }
                    if let Some(h) = hwnd {
                        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                        let _ = SetWindowPos(
                            h,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
                Ok(false) => {
                    if let Some(h) = hwnd {
                        let _ = ShowWindow(h, SW_HIDE);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Create the (hidden) banner window: frameless, topmost, non-activatable.
fn create_banner(class_name: windows::core::PCWSTR) -> Option<HWND> {
    // SAFETY: window creation on the owning thread; all parameters are static.
    unsafe {
        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(0);
        let x = (screen_w - BANNER_WIDTH - MARGIN).max(0);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("RCC remote control active"),
            WS_POPUP,
            x,
            MARGIN,
            BANNER_WIDTH,
            BANNER_HEIGHT,
            None,
            None,
            None,
            None,
        )
        .ok()
    }
}
