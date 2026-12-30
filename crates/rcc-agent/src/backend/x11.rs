//! Linux/X11 capture backend (x11rb, pure Rust — no C headers needed).
//!
//! Xvfb-testable: any X server with a working root window works, which is what
//! the CI `linux-x11-injection` job exercises via `xvfb-run`.

use base64::Engine;
use rcc_core::{
    codes, DisplayInfo, ImageFormat, Region, RpcError, ScreenshotParams, ScreenshotResult,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as RandRConnectionExt;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat as XImageFormat};
use x11rb::rust_connection::RustConnection;

use super::PlatformBackend;

pub struct X11Backend;

impl PlatformBackend for X11Backend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError> {
        with_conn(|conn, screen, root| {
            match conn.randr_get_monitors(root, true).map_err(xerr)?.reply() {
                Ok(reply) if !reply.monitors.is_empty() => Ok(reply
                    .monitors
                    .iter()
                    .enumerate()
                    .map(|(id, m)| DisplayInfo {
                        id: id as u64,
                        x: m.x as i32,
                        y: m.y as i32,
                        width: u32::from(m.width),
                        height: u32::from(m.height),
                        scale_factor: 1.0,
                    })
                    .collect()),
                // No RANDR monitors (e.g. minimal Xvfb): report the root window.
                _ => Ok(vec![root_display(conn, screen, root)?]),
            }
        })
    }

    fn screenshot(&self, params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError> {
        with_conn(|conn, screen, root| capture(conn, screen, root, params))
    }
}

fn with_conn<T>(
    f: impl FnOnce(&RustConnection, usize, x11rb::protocol::xproto::Window) -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| {
        RpcError::new(
            codes::BACKEND_ERROR,
            format!("cannot connect to X11 display: {e}"),
        )
    })?;
    let root = conn.setup().roots[screen].root;
    f(&conn, screen, root)
}

fn xerr(e: impl std::fmt::Display) -> RpcError {
    RpcError::new(codes::BACKEND_ERROR, format!("X11 request failed: {e}"))
}

fn root_display(
    conn: &RustConnection,
    _screen: usize,
    root: x11rb::protocol::xproto::Window,
) -> Result<DisplayInfo, RpcError> {
    let geom = conn
        .get_geometry(root)
        .map_err(xerr)?
        .reply()
        .map_err(xerr)?;
    Ok(DisplayInfo {
        id: 0,
        x: 0,
        y: 0,
        width: u32::from(geom.width),
        height: u32::from(geom.height),
        scale_factor: 1.0,
    })
}

fn capture(
    conn: &RustConnection,
    screen: usize,
    root: x11rb::protocol::xproto::Window,
    params: &ScreenshotParams,
) -> Result<ScreenshotResult, RpcError> {
    if params.format == Some(ImageFormat::Webp) {
        return Err(RpcError::new(
            codes::UNSUPPORTED,
            "webp encoding is not implemented yet; use jpeg",
        ));
    }
    let displays = match conn.randr_get_monitors(root, true).map_err(xerr)?.reply() {
        Ok(r) if !r.monitors.is_empty() => r
            .monitors
            .iter()
            .enumerate()
            .map(|(id, m)| DisplayInfo {
                id: id as u64,
                x: m.x as i32,
                y: m.y as i32,
                width: u32::from(m.width),
                height: u32::from(m.height),
                scale_factor: 1.0,
            })
            .collect(),
        _ => vec![root_display(conn, screen, root)?],
    };

    let display_id = params.display.unwrap_or(0);
    let display = displays
        .iter()
        .find(|d| d.id == display_id)
        .ok_or_else(|| {
            RpcError::new(
                codes::UNKNOWN_DISPLAY,
                format!("no display with id {display_id}"),
            )
        })?;

    let region = params.region.clone().unwrap_or(Region {
        x: 0,
        y: 0,
        width: display.width,
        height: display.height,
    });
    if region.width == 0 || region.height == 0 {
        return Err(RpcError::new(
            codes::INVALID_PARAMS,
            "region width/height must be > 0",
        ));
    }
    if region.x < 0
        || region.y < 0
        || region.x as u64 + region.width as u64 > display.width as u64
        || region.y as u64 + region.height as u64 > display.height as u64
    {
        return Err(RpcError::new(
            codes::OUT_OF_BOUNDS,
            format!(
                "region {}x{}+{}+{} exceeds display {}x{}",
                region.width, region.height, region.x, region.y, display.width, display.height
            ),
        ));
    }

    let img = conn
        .get_image(
            XImageFormat::Z_PIXMAP,
            root,
            i16::try_from(display.x + region.x).map_err(|_| {
                RpcError::new(
                    codes::OUT_OF_BOUNDS,
                    "region origin outside X11 coordinate space",
                )
            })?,
            i16::try_from(display.y + region.y).map_err(|_| {
                RpcError::new(
                    codes::OUT_OF_BOUNDS,
                    "region origin outside X11 coordinate space",
                )
            })?,
            region.width as u16,
            region.height as u16,
            !0u32,
        )
        .map_err(xerr)?
        .reply()
        .map_err(xerr)?;

    let rgb = to_rgb8(
        conn,
        screen,
        &img.data,
        region.width as usize,
        region.height as usize,
    )?;
    let quality = params.quality.unwrap_or(80).clamp(1, 100);
    let jpeg = encode_jpeg(&rgb, region.width, region.height, quality)?;

    Ok(ScreenshotResult {
        display: display.id,
        format: "jpeg".to_string(),
        width: region.width,
        height: region.height,
        scale_factor: display.scale_factor,
        data_base64: base64::engine::general_purpose::STANDARD.encode(jpeg),
    })
}

/// Convert a ZPixmap 24/32bpp image to RGB8, honoring the server's byte order
/// and the root visual's channel masks.
fn to_rgb8(
    conn: &RustConnection,
    screen: usize,
    data: &[u8],
    width: usize,
    height: usize,
) -> Result<Vec<u8>, RpcError> {
    let setup = conn.setup();
    let root = &setup.roots[screen];
    let visual = root
        .allowed_depths
        .iter()
        .flat_map(|d| d.visuals.iter())
        .find(|v| v.visual_id == root.root_visual)
        .ok_or_else(|| RpcError::new(codes::BACKEND_ERROR, "root visual not found"))?;
    let red = mask_shift(visual.red_mask);
    let green = mask_shift(visual.green_mask);
    let blue = mask_shift(visual.blue_mask);
    let lsb_first = setup.image_byte_order == x11rb::protocol::xproto::ImageOrder::LSB_FIRST;

    let mut out = Vec::with_capacity(width * height * 3);
    for px in data.as_chunks::<4>().0.iter().take(width * height) {
        let value = if lsb_first {
            u32::from(px[0])
                | u32::from(px[1]) << 8
                | u32::from(px[2]) << 16
                | u32::from(px[3]) << 24
        } else {
            u32::from(px[3])
                | u32::from(px[2]) << 8
                | u32::from(px[1]) << 16
                | u32::from(px[0]) << 24
        };
        out.push(channel(value, red));
        out.push(channel(value, green));
        out.push(channel(value, blue));
    }
    Ok(out)
}

fn mask_shift(mask: u32) -> (u32, u32) {
    if mask == 0 {
        return (0, 0);
    }
    let shift = mask.trailing_zeros();
    let bits = mask >> shift;
    let bits = 32 - bits.leading_zeros();
    (mask, bits)
}

fn channel(value: u32, (mask, bits): (u32, u32)) -> u8 {
    if mask == 0 {
        return 0;
    }
    let v = (value & mask) >> (mask.trailing_zeros());
    // Scale the channel up to 8 bits if the visual is narrower (e.g. 16bpp).
    if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        let v = v << (8 - bits);
        (v | (v >> bits)) as u8
    }
}

fn encode_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, RpcError> {
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality);
    enc.encode(
        rgb,
        width as u16,
        height as u16,
        jpeg_encoder::ColorType::Rgb,
    )
    .map_err(|e| RpcError::new(codes::BACKEND_ERROR, format!("jpeg encode: {e}")))?;
    Ok(out)
}
