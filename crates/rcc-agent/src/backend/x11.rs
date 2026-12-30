//! Linux/X11 capture backend (x11rb, pure Rust — no C headers needed).
//!
//! Xvfb-testable: any X server with a working root window works, which is what
//! the CI `linux-x11-injection` job exercises via `xvfb-run`.

use base64::Engine;
use rcc_core::{
    codes, DisplayInfo, ImageFormat, KeyDirection, KeyParams, Modifier, MouseButton,
    MouseClickParams, MouseDoubleClickParams, MouseDragParams, MouseMoveParams, Region, RpcError,
    ScreenshotParams, ScreenshotResult, ScrollDirection, ScrollParams, TypeTextParams,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as RandRConnectionExt;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat as XImageFormat, Keycode};
use x11rb::protocol::xtest::ConnectionExt as XTestConnectionExt;
use x11rb::rust_connection::RustConnection;

use super::PlatformBackend;

/// X protocol event types used with XTest fake input.
const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const BUTTON_PRESS: u8 = 4;
const BUTTON_RELEASE: u8 = 5;
const MOTION_NOTIFY: u8 = 6;
/// XTest `deviceid` 0 = the current (virtual core) device.
const XTEST_DEVICE: u8 = 0;
/// X button detail numbers for wheel scroll events.
const SCROLL_BUTTONS: [(ScrollDirection, u8); 4] = [
    (ScrollDirection::Up, 4),
    (ScrollDirection::Down, 5),
    (ScrollDirection::Left, 6),
    (ScrollDirection::Right, 7),
];
/// X keysyms for modifier keys (XK_Shift_L, XK_Control_L, XK_Alt_L, XK_Super_L).
const SHIFT_L: u32 = 0xffe1;
const CONTROL_L: u32 = 0xffe3;
const ALT_L: u32 = 0xffe9;
const SUPER_L: u32 = 0xffeb;

pub struct X11Backend;

impl PlatformBackend for X11Backend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError> {
        with_conn(displays)
    }

    fn screenshot(&self, params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError> {
        with_conn(|conn, screen, root| capture(conn, screen, root, params))
    }

    fn mouse_move(&self, params: &MouseMoveParams) -> Result<(), RpcError> {
        with_conn(|conn, screen, root| {
            let (x, y) = resolve_point(conn, screen, root, params.display, params.x, params.y)?;
            fake_motion(conn, root, x, y)?;
            sync(conn)
        })
    }

    fn mouse_click(&self, params: &MouseClickParams) -> Result<(), RpcError> {
        with_conn(|conn, screen, root| {
            let count = params.count.unwrap_or(1).max(1);
            if let (Some(x), Some(y)) = (params.x, params.y) {
                let (x, y) = resolve_point(conn, screen, root, params.display, x, y)?;
                fake_motion(conn, root, x, y)?;
            }
            for _ in 0..count {
                fake_button(conn, root, button_number(params.button), BUTTON_PRESS)?;
                fake_button(conn, root, button_number(params.button), BUTTON_RELEASE)?;
            }
            sync(conn)
        })
    }

    fn mouse_double_click(&self, params: &MouseDoubleClickParams) -> Result<(), RpcError> {
        self.mouse_click(&MouseClickParams {
            display: params.display,
            x: params.x,
            y: params.y,
            button: MouseButton::Left,
            count: Some(2),
        })
    }

    fn mouse_drag(&self, params: &MouseDragParams) -> Result<(), RpcError> {
        with_conn(|conn, screen, root| {
            let (fx, fy) = resolve_point(
                conn,
                screen,
                root,
                params.display,
                params.from.x,
                params.from.y,
            )?;
            fake_motion(conn, root, fx, fy)?;
            let button = button_number(params.button.unwrap_or(MouseButton::Left));
            fake_button(conn, root, button, BUTTON_PRESS)?;
            let (tx, ty) =
                resolve_point(conn, screen, root, params.display, params.to.x, params.to.y)?;
            fake_motion(conn, root, tx, ty)?;
            fake_button(conn, root, button, BUTTON_RELEASE)?;
            sync(conn)
        })
    }

    fn scroll(&self, params: &ScrollParams) -> Result<(), RpcError> {
        with_conn(|conn, screen, root| {
            if let (Some(x), Some(y)) = (params.x, params.y) {
                let (x, y) = resolve_point(conn, screen, root, params.display, x, y)?;
                fake_motion(conn, root, x, y)?;
            }
            let button = SCROLL_BUTTONS
                .iter()
                .find(|(dir, _)| *dir == params.direction)
                .map(|(_, b)| *b)
                .expect("all scroll directions covered");
            for _ in 0..params.delta.max(1) {
                fake_button(conn, root, button, BUTTON_PRESS)?;
                fake_button(conn, root, button, BUTTON_RELEASE)?;
            }
            sync(conn)
        })
    }

    fn key(&self, params: &KeyParams) -> Result<(), RpcError> {
        with_conn(|conn, _screen, root| {
            let map = Keymap::load(conn)?;
            let keycode = map.keycode_for_keysym(keysym_for_name(&params.key)?)?;
            let modifiers = params.modifiers.clone().unwrap_or_default();
            let direction = params.direction.unwrap_or(KeyDirection::Tap);
            let mod_keycodes = modifier_keycodes(&map, &modifiers)?;
            if direction != KeyDirection::Release {
                for kc in &mod_keycodes {
                    fake_key(conn, root, *kc, KEY_PRESS)?;
                }
                fake_key(conn, root, keycode, KEY_PRESS)?;
            }
            if direction != KeyDirection::Press {
                fake_key(conn, root, keycode, KEY_RELEASE)?;
                for kc in mod_keycodes.iter().rev() {
                    fake_key(conn, root, *kc, KEY_RELEASE)?;
                }
            }
            sync(conn)
        })
    }

    fn type_text(&self, params: &TypeTextParams) -> Result<(), RpcError> {
        with_conn(|conn, _screen, root| {
            let map = Keymap::load(conn)?;
            let shift = map.keycode_for_keysym(SHIFT_L)?;
            for ch in params.text.chars() {
                let keysym = char_keysym(ch)?;
                let (keycode, needs_shift) = map.keycode_and_shift_for_keysym(keysym)?;
                if needs_shift {
                    fake_key(conn, root, shift, KEY_PRESS)?;
                }
                fake_key(conn, root, keycode, KEY_PRESS)?;
                fake_key(conn, root, keycode, KEY_RELEASE)?;
                if needs_shift {
                    fake_key(conn, root, shift, KEY_RELEASE)?;
                }
            }
            sync(conn)
        })
    }
}

/// XTest fake absolute pointer motion to root-window coordinates.
fn fake_motion(
    conn: &RustConnection,
    root: x11rb::protocol::xproto::Window,
    x: i16,
    y: i16,
) -> Result<(), RpcError> {
    conn.xtest_fake_input(MOTION_NOTIFY, 0, 0, root, x, y, XTEST_DEVICE)
        .map_err(xerr)?;
    Ok(())
}

/// XTest fake button press/release (`detail` = X button number).
fn fake_button(
    conn: &RustConnection,
    root: x11rb::protocol::xproto::Window,
    button: u8,
    event: u8,
) -> Result<(), RpcError> {
    conn.xtest_fake_input(event, button, 0, root, 0, 0, XTEST_DEVICE)
        .map_err(xerr)?;
    Ok(())
}

/// XTest fake key press/release (`detail` = keycode).
fn fake_key(
    conn: &RustConnection,
    root: x11rb::protocol::xproto::Window,
    keycode: Keycode,
    event: u8,
) -> Result<(), RpcError> {
    conn.xtest_fake_input(event, keycode, 0, root, 0, 0, XTEST_DEVICE)
        .map_err(xerr)?;
    Ok(())
}

/// Roundtrip barrier: guarantees the server has processed every request this
/// connection sent (injection included) before the caller returns / the
/// connection closes. Without it, XTest events can be lost when the backend's
/// short-lived connection goes away.
fn sync(conn: &RustConnection) -> Result<(), RpcError> {
    conn.get_input_focus()
        .map_err(xerr)?
        .reply()
        .map_err(xerr)?;
    Ok(())
}

fn button_number(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
    }
}

/// Validate and convert an absolute screen point to X11 i16 coordinates.
///
/// With a display id the point must lie inside that display; without one it
/// must lie inside the root window (the whole screen).
fn resolve_point(
    conn: &RustConnection,
    screen: usize,
    root: x11rb::protocol::xproto::Window,
    display: Option<u64>,
    x: i32,
    y: i32,
) -> Result<(i16, i16), RpcError> {
    let inside = |dx: i32, dy: i32, w: u32, h: u32| {
        x >= dx && y >= dy && (x - dx) < w as i32 && (y - dy) < h as i32
    };
    match display {
        Some(id) => {
            let d = displays(conn, screen, root)?
                .into_iter()
                .find(|d| d.id == id)
                .ok_or_else(|| {
                    RpcError::new(codes::UNKNOWN_DISPLAY, format!("no display with id {id}"))
                })?;
            if !inside(d.x, d.y, d.width, d.height) {
                return Err(RpcError::new(
                    codes::OUT_OF_BOUNDS,
                    format!(
                        "point {x},{y} is outside display {id} ({}x{}+{}+{})",
                        d.width, d.height, d.x, d.y
                    ),
                ));
            }
        }
        None => {
            let geom = conn
                .get_geometry(root)
                .map_err(xerr)?
                .reply()
                .map_err(xerr)?;
            if !inside(0, 0, u32::from(geom.width), u32::from(geom.height)) {
                return Err(RpcError::new(
                    codes::OUT_OF_BOUNDS,
                    format!("point {x},{y} is outside the screen"),
                ));
            }
        }
    }
    let x = i16::try_from(x)
        .map_err(|_| RpcError::new(codes::OUT_OF_BOUNDS, "point outside X11 coordinate space"))?;
    let y = i16::try_from(y)
        .map_err(|_| RpcError::new(codes::OUT_OF_BOUNDS, "point outside X11 coordinate space"))?;
    Ok((x, y))
}

/// Modifier keycodes in press order (shift, ctrl, alt, super).
fn modifier_keycodes(map: &Keymap, modifiers: &[Modifier]) -> Result<Vec<Keycode>, RpcError> {
    let mut out = Vec::with_capacity(modifiers.len());
    for m in modifiers {
        let keysym = match m {
            Modifier::Shift => SHIFT_L,
            Modifier::Ctrl => CONTROL_L,
            Modifier::Alt => ALT_L,
            Modifier::Super => SUPER_L,
        };
        out.push(map.keycode_for_keysym(keysym)?);
    }
    Ok(out)
}

/// Keysym for a `key` parameter: a single character or an X keysym name.
fn keysym_for_name(name: &str) -> Result<u32, RpcError> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return char_keysym(c);
    }
    keysym_for_named_key(name)
        .or_else(|| keysym_for_named_key(&name.to_ascii_lowercase()))
        .ok_or_else(|| {
            RpcError::new(
                codes::INVALID_PARAMS,
                format!("unknown key name {name:?}; use an X keysym name (e.g. Return, F1) or a single character"),
            )
        })
}

/// Keysym table for common named keys (matched case-insensitively).
fn keysym_for_named_key(name: &str) -> Option<u32> {
    Some(match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => 0xff0d,
        "tab" => 0xff09,
        "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "home" => 0xff50,
        "end" => 0xff57,
        "page_up" | "pageup" => 0xff55,
        "page_down" | "pagedown" => 0xff56,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "space" => 0x20,
        "insert" => 0xff63,
        "f1" => 0xffbe,
        "f2" => 0xffbf,
        "f3" => 0xffc0,
        "f4" => 0xffc1,
        "f5" => 0xffc2,
        "f6" => 0xffc3,
        "f7" => 0xffc4,
        "f8" => 0xffc5,
        "f9" => 0xffc6,
        "f10" => 0xffc7,
        "f11" => 0xffc8,
        "f12" => 0xffc9,
        _ => return None,
    })
}

/// Keysym for a character: ASCII printable maps to its own code; anything else
/// uses the Unicode keysym convention (0x01000000 + codepoint).
fn char_keysym(c: char) -> Result<u32, RpcError> {
    let cp = c as u32;
    if (0x20..=0x7e).contains(&cp) {
        Ok(cp)
    } else if cp <= 0x10ffff {
        Ok(0x0100_0000 + cp)
    } else {
        Err(RpcError::new(
            codes::INVALID_PARAMS,
            format!("cannot type character {c:?}"),
        ))
    }
}

/// The server keyboard mapping: keysym -> (keycode, column index).
struct Keymap {
    min: Keycode,
    per_keycode: usize,
    keysyms: Vec<u32>,
}

impl Keymap {
    fn load(conn: &RustConnection) -> Result<Self, RpcError> {
        let setup = conn.setup();
        let count = (setup.max_keycode - setup.min_keycode).saturating_add(1);
        let reply = conn
            .get_keyboard_mapping(setup.min_keycode, count)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        Ok(Self {
            min: setup.min_keycode,
            per_keycode: reply.keysyms_per_keycode as usize,
            keysyms: reply.keysyms,
        })
    }

    /// All (keycode, column) pairs bound to `keysym`, lowest column first.
    fn bindings(&self, keysym: u32) -> Vec<(Keycode, usize)> {
        let mut out = Vec::new();
        if self.per_keycode == 0 {
            return out;
        }
        for (i, ks) in self.keysyms.iter().enumerate() {
            if *ks == keysym {
                out.push((
                    self.min + (i / self.per_keycode) as u8,
                    i % self.per_keycode,
                ));
            }
        }
        out.sort_by_key(|(_, col)| *col);
        out
    }

    fn keycode_for_keysym(&self, keysym: u32) -> Result<Keycode, RpcError> {
        self.keycode_and_shift_for_keysym(keysym).map(|(kc, _)| kc)
    }

    /// Keycode bound to `keysym` plus whether the shifted column is used.
    ///
    /// Columns are 0 = unshifted, 1 = shifted, 2 = numlock, 3 = numlock+shift;
    /// odd columns require the Shift modifier.
    fn keycode_and_shift_for_keysym(&self, keysym: u32) -> Result<(Keycode, bool), RpcError> {
        self.bindings(keysym)
            .first()
            .map(|(kc, col)| (*kc, col % 2 == 1))
            .ok_or_else(|| {
                RpcError::new(
                    codes::BACKEND_ERROR,
                    format!("no keycode bound to keysym 0x{keysym:x} in the server keymap"),
                )
            })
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

/// All displays: RANDR monitors when present, else the root window (minimal
/// servers like Xvfb).
fn displays(
    conn: &RustConnection,
    screen: usize,
    root: x11rb::protocol::xproto::Window,
) -> Result<Vec<DisplayInfo>, RpcError> {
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
    let displays = displays(conn, screen, root)?;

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
