//! Platform screen-capture backends.
//!
//! One backend per platform, all implementing [`PlatformBackend`]. Linux/X11
//! (x11rb, pure Rust) is the dev/testing platform from M1; Windows and macOS
//! capture land in parallel milestones and return `UNSUPPORTED` until then.

use rcc_core::{DisplayInfo, RpcError, ScreenshotParams, ScreenshotResult};

pub trait PlatformBackend: Send + Sync {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError>;
    fn screenshot(&self, params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError>;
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
    }
}

#[cfg(target_os = "linux")]
mod x11;
