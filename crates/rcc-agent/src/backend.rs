//! Platform screen-capture backends.
//!
//! One backend per platform, all implementing [`PlatformBackend`]. Linux/X11
//! (x11rb, pure Rust) is the dev/testing platform from M1; Windows
//! (SendInput/GDI) landed in M2–M4; macOS (CoreGraphics) is compile-gated in
//! Phase A with runtime validation pending. Other platforms return
//! `UNSUPPORTED`.

use rcc_core::{
    DisplayInfo, KeyParams, MouseClickParams, MouseDoubleClickParams, MouseDragParams,
    MouseMoveParams, RpcError, ScreenshotParams, ScreenshotResult, ScrollParams, TypeTextParams,
};

pub trait PlatformBackend: Send + Sync {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError>;
    fn screenshot(&self, params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError>;
    fn mouse_move(&self, params: &MouseMoveParams) -> Result<(), RpcError>;
    fn mouse_click(&self, params: &MouseClickParams) -> Result<(), RpcError>;
    fn mouse_double_click(&self, params: &MouseDoubleClickParams) -> Result<(), RpcError>;
    fn mouse_drag(&self, params: &MouseDragParams) -> Result<(), RpcError>;
    fn scroll(&self, params: &ScrollParams) -> Result<(), RpcError>;
    fn key(&self, params: &KeyParams) -> Result<(), RpcError>;
    fn type_text(&self, params: &TypeTextParams) -> Result<(), RpcError>;
}

/// Construct the backend for the current platform.
pub fn backend() -> Box<dyn PlatformBackend> {
    #[cfg(target_os = "linux")]
    return Box::new(x11::X11Backend);
    #[cfg(target_os = "windows")]
    return Box::new(windows_backend::WindowsBackend);
    #[cfg(target_os = "macos")]
    return Box::new(macos_backend::MacOsBackend);
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    return Box::new(stub::StubBackend);
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn unsupported(what: &str) -> RpcError {
    RpcError::new(
        rcc_core::codes::UNSUPPORTED,
        format!("{what} is not implemented on this platform yet"),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod stub {
    use super::*;

    pub struct StubBackend;

    impl PlatformBackend for StubBackend {
        fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError> {
            Err(unsupported("list_displays"))
        }
        fn screenshot(&self, _params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError> {
            Err(unsupported("screenshot"))
        }
        fn mouse_move(&self, _params: &MouseMoveParams) -> Result<(), RpcError> {
            Err(unsupported("mouse_move"))
        }
        fn mouse_click(&self, _params: &MouseClickParams) -> Result<(), RpcError> {
            Err(unsupported("mouse_click"))
        }
        fn mouse_double_click(&self, _params: &MouseDoubleClickParams) -> Result<(), RpcError> {
            Err(unsupported("mouse_double_click"))
        }
        fn mouse_drag(&self, _params: &MouseDragParams) -> Result<(), RpcError> {
            Err(unsupported("mouse_drag"))
        }
        fn scroll(&self, _params: &ScrollParams) -> Result<(), RpcError> {
            Err(unsupported("scroll"))
        }
        fn key(&self, _params: &KeyParams) -> Result<(), RpcError> {
            Err(unsupported("key"))
        }
        fn type_text(&self, _params: &TypeTextParams) -> Result<(), RpcError> {
            Err(unsupported("type_text"))
        }
    }
}

// The Windows backend is the only consumer, but the module stays compiled on
// every platform so its pure logic is unit-tested in CI on Linux.
mod encode;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod win_input;
#[cfg(target_os = "windows")]
mod windows_backend;
#[cfg(target_os = "linux")]
mod x11;
// Same pattern for the macOS backend: the keycode/scaling tables stay
// compiled everywhere for unit tests; the CoreGraphics calls are macOS-only.
#[cfg(target_os = "macos")]
mod macos_backend;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos_keys;

/// macOS only: warn at startup when the TCC permissions the backend needs
/// (Accessibility, Screen Recording) are missing.
#[cfg(target_os = "macos")]
pub fn check_tcc_permissions() {
    macos_backend::check_tcc_permissions();
}
