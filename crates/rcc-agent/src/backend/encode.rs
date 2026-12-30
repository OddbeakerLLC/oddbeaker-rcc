//! Shared screenshot encoding helpers (platform-neutral).
//!
//! Both capture backends (X11, Windows) produce RGB8 pixels and encode them
//! here, so format handling and quality clamping stay identical everywhere.

use rcc_core::{codes, ImageFormat, RpcError};

/// Encode RGB8 pixels as JPEG at `quality` (clamped to 1..=100).
pub fn encode_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, RpcError> {
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    enc.encode(
        rgb,
        width as u16,
        height as u16,
        jpeg_encoder::ColorType::Rgb,
    )
    .map_err(|e| RpcError::new(codes::BACKEND_ERROR, format!("jpeg encode: {e}")))?;
    Ok(out)
}

/// Reject formats v1 does not encode yet (`webp` is reserved).
pub fn check_format(format: Option<ImageFormat>) -> Result<(), RpcError> {
    if format == Some(ImageFormat::Webp) {
        return Err(RpcError::new(
            codes::UNSUPPORTED,
            "webp encoding is not implemented yet; use jpeg",
        ));
    }
    Ok(())
}
