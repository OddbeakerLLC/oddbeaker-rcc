//! Platform screen-capture backends.
//!
//! One backend per platform, all implementing [`PlatformBackend`]. Linux/X11
//! (x11rb, pure Rust) is the dev/testing platform from M1; Windows and macOS
//! capture land in parallel milestones and return `UNSUPPORTED` until then.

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
    #[cfg(not(target_os = "linux"))]
    return Box::new(stub::StubBackend);
}

#[cfg(not(target_os = "linux"))]
fn unsupported(what: &str) -> RpcError {
    RpcError::new(
        codes::UNSUPPORTED,
        format!("{what} is not implemented on this platform yet (M1 ships Linux/X11 capture)"),
    )
}

#[cfg(not(target_os = "linux"))]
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

#[cfg(target_os = "linux")]
mod x11;
