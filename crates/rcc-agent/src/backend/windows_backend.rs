//! Windows backend: SendInput input + GDI screen capture.
//!
//! Mouse + keyboard injection via `SendInput`, mirroring the Linux/X11
//! backend's behavior: absolute screen coordinates, bounds-checked against
//! the target display (or the whole virtual desktop when no display is
//! given), the same named-key surface, and the same error codes. Screen
//! capture uses GDI (`BitBlt` into a compatible bitmap, `GetDIBits` into a
//! top-down 32bpp buffer) — the simple, always-available v1 path; DXGI
//! duplication is a future optimization.
//!
//! Coordinates are normalized over the **virtual desktop** (the bounding box
//! of all monitors, `SM_*VIRTUALSCREEN`) using `MOUSEEVENTF_VIRTUALDESK`, so
//! multi-monitor setups behave like the X11 root screen. `type_text` injects
//! UTF-16 code units via `KEYEVENTF_UNICODE` (layout-independent); `key`
//! resolves single characters through `VkKeyScanW` so punctuation follows the
//! active keyboard layout, like the X11 backend follows the server keymap.

use base64::Engine;
use rcc_core::{
    codes, DisplayInfo, KeyDirection, KeyParams, Modifier, MouseButton, MouseClickParams,
    MouseDoubleClickParams, MouseDragParams, MouseMoveParams, RpcError, ScreenshotParams,
    ScreenshotResult, ScrollDirection, ScrollParams, TypeTextParams,
};
use windows::core::BOOL;
use windows::Win32::Foundation::{GetLastError, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HMONITOR, MONITORINFO,
    SRCCOPY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, VkKeyScanW, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::encode::{check_format, encode_jpeg};
use super::win_input::{self, WHEEL_DELTA};
use super::PlatformBackend;

pub struct WindowsBackend;

impl PlatformBackend for WindowsBackend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError> {
        monitors()
    }

    fn screenshot(&self, params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError> {
        check_format(params.format)?;
        let displays = monitors()?;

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

        let region = win_input::resolve_region(display, params.region.clone())?;

        // Source rectangle in virtual-desktop coordinates (monitor origins can
        // be negative on multi-monitor layouts).
        let rgb = capture_region(
            display.x + region.x,
            display.y + region.y,
            region.width,
            region.height,
        )?;
        let jpeg = encode_jpeg(
            &rgb,
            region.width,
            region.height,
            params.quality.unwrap_or(80),
        )?;

        Ok(ScreenshotResult {
            display: display.id,
            format: "jpeg".to_string(),
            width: region.width,
            height: region.height,
            scale_factor: display.scale_factor,
            data_base64: base64::engine::general_purpose::STANDARD.encode(jpeg),
        })
    }

    fn mouse_move(&self, params: &MouseMoveParams) -> Result<(), RpcError> {
        let (x, y) = resolve_point(params.display, params.x, params.y)?;
        let (dx, dy) = normalized(x, y)?;
        send_mouse(MOVE_ABS, dx, dy, 0)
    }

    fn mouse_click(&self, params: &MouseClickParams) -> Result<(), RpcError> {
        if let (Some(x), Some(y)) = (params.x, params.y) {
            let (x, y) = resolve_point(params.display, x, y)?;
            let (dx, dy) = normalized(x, y)?;
            send_mouse(MOVE_ABS, dx, dy, 0)?;
        }
        let (down, up) = button_flags(params.button);
        let count = params.count.unwrap_or(1).max(1);
        for _ in 0..count {
            send_mouse(down, 0, 0, 0)?;
            send_mouse(up, 0, 0, 0)?;
        }
        Ok(())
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
        let (fx, fy) = resolve_point(params.display, params.from.x, params.from.y)?;
        let (dx, dy) = normalized(fx, fy)?;
        send_mouse(MOVE_ABS, dx, dy, 0)?;
        let (down, up) = button_flags(params.button.unwrap_or(MouseButton::Left));
        send_mouse(down, 0, 0, 0)?;
        let (tx, ty) = resolve_point(params.display, params.to.x, params.to.y)?;
        let (dx, dy) = normalized(tx, ty)?;
        send_mouse(MOVE_ABS, dx, dy, 0)?;
        send_mouse(up, 0, 0, 0)
    }

    fn scroll(&self, params: &ScrollParams) -> Result<(), RpcError> {
        if let (Some(x), Some(y)) = (params.x, params.y) {
            let (x, y) = resolve_point(params.display, x, y)?;
            let (dx, dy) = normalized(x, y)?;
            send_mouse(MOVE_ABS, dx, dy, 0)?;
        }
        let (flags, data) = match params.direction {
            ScrollDirection::Up => (MOUSEEVENTF_WHEEL, WHEEL_DELTA as u32),
            ScrollDirection::Down => (MOUSEEVENTF_WHEEL, (-WHEEL_DELTA) as u32),
            ScrollDirection::Right => (MOUSEEVENTF_HWHEEL, WHEEL_DELTA as u32),
            ScrollDirection::Left => (MOUSEEVENTF_HWHEEL, (-WHEEL_DELTA) as u32),
        };
        for _ in 0..params.delta.max(1) {
            send_mouse(flags, 0, 0, data)?;
        }
        Ok(())
    }

    fn key(&self, params: &KeyParams) -> Result<(), RpcError> {
        let (vk, auto_shift) = resolve_vk(&params.key)?;
        let mut modifiers = params.modifiers.clone().unwrap_or_default();
        if auto_shift && !modifiers.contains(&Modifier::Shift) {
            modifiers.push(Modifier::Shift);
        }
        let direction = params.direction.unwrap_or(KeyDirection::Tap);
        let mod_vks = modifier_vks(&modifiers);
        let scan = scan_code(vk);
        if direction != KeyDirection::Release {
            for m in &mod_vks {
                send_key(*m, scan_code(*m), false)?;
            }
            send_key(vk, scan, false)?;
        }
        if direction != KeyDirection::Press {
            send_key(vk, scan, true)?;
            for m in mod_vks.iter().rev() {
                send_key(*m, scan_code(*m), true)?;
            }
        }
        Ok(())
    }

    fn type_text(&self, params: &TypeTextParams) -> Result<(), RpcError> {
        // Inject UTF-16 code units with KEYEVENTF_UNICODE: works for any text
        // regardless of the active layout (surrogate pairs included).
        let units: Vec<u16> = params.text.encode_utf16().collect();
        if units.is_empty() {
            return Ok(());
        }
        let mut inputs = Vec::with_capacity(units.len() * 2);
        for unit in units {
            inputs.push(unicode_event(unit, false));
            inputs.push(unicode_event(unit, true));
        }
        send_inputs(&inputs)
    }
}

/// `MOUSEEVENTF_MOVE | ABSOLUTE | VIRTUALDESK`: absolute motion over the
/// whole virtual desktop.
const MOVE_ABS: MOUSE_EVENT_FLAGS =
    MOUSE_EVENT_FLAGS(MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_ABSOLUTE.0 | MOUSEEVENTF_VIRTUALDESK.0);

/// Mouse event flags for a button's press/release pair.
fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    }
}

/// Virtual-key code for a `key` parameter: a named key, or a single character
/// resolved through the active layout (`VkKeyScanW`).
fn resolve_vk(key: &str) -> Result<(VIRTUAL_KEY, bool), RpcError> {
    if let Some(vk) = win_input::vk_for_named_key(key) {
        return Ok((VIRTUAL_KEY(vk), false));
    }
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if let Some(vk) = win_input::vk_for_char(c) {
            return Ok((VIRTUAL_KEY(vk), false));
        }
        // Layout-dependent character: VkKeyScanW gives the VK plus the
        // shift state needed to produce it (low byte VK, high byte shift
        // flags: 1 = shift, 2 = ctrl, 4 = alt).
        let scanned = unsafe { VkKeyScanW(wchar(c)?) };
        if scanned != -1 {
            let vk = VIRTUAL_KEY((scanned & 0xff) as u16);
            let shift_state = (scanned >> 8) & 0xff;
            if shift_state & 0x06 != 0 {
                return Err(RpcError::new(
                    codes::BACKEND_ERROR,
                    format!("character {c:?} requires Ctrl/Alt on the active keyboard layout"),
                ));
            }
            return Ok((vk, shift_state & 0x01 != 0));
        }
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            format!("no key bound to character {c:?} in the active keyboard layout"),
        ));
    }
    Err(RpcError::new(
        codes::INVALID_PARAMS,
        format!("unknown key name {key:?}; use a key name (e.g. Return, F1) or a single character"),
    ))
}

/// Encode a `char` as a UTF-16 code unit when it is on the BMP.
fn wchar(c: char) -> Result<u16, RpcError> {
    let mut buf = [0u16; 2];
    let encoded = c.encode_utf16(&mut buf);
    if encoded.len() == 1 {
        Ok(encoded[0])
    } else {
        Err(RpcError::new(
            codes::INVALID_PARAMS,
            format!("cannot type surrogate character {c:?} with `key`; use `type_text`"),
        ))
    }
}

/// Modifier virtual keys in press order (shift, ctrl, alt, super).
fn modifier_vks(modifiers: &[Modifier]) -> Vec<VIRTUAL_KEY> {
    modifiers
        .iter()
        .map(|m| match m {
            Modifier::Shift => VK_SHIFT,
            Modifier::Ctrl => VK_CONTROL,
            Modifier::Alt => VK_MENU,
            Modifier::Super => VK_LWIN,
        })
        .collect()
}

/// Scan code for a virtual key (`MapVirtualKeyW`), so applications that read
/// scan codes (games, low-level hooks) see well-formed events.
fn scan_code(vk: VIRTUAL_KEY) -> u16 {
    (unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) } & 0xffff) as u16
}

fn send_mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, mouse_data: u32) -> Result<(), RpcError> {
    send_inputs(&[mouse_input(MOUSEINPUT {
        dx,
        dy,
        mouseData: mouse_data,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
    })])
}

fn send_key(vk: VIRTUAL_KEY, scan: u16, up: bool) -> Result<(), RpcError> {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    send_inputs(&[key_input(KEYBDINPUT {
        wVk: vk,
        wScan: scan,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
    })])
}

/// One `KEYEVENTF_UNICODE` press/release pair member for a UTF-16 unit.
fn unicode_event(unit: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(KEYBDINPUT {
        wVk: VIRTUAL_KEY(0),
        wScan: unit,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
    })
}

fn mouse_input(mi: MOUSEINPUT) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    }
}

fn key_input(ki: KEYBDINPUT) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    }
}

/// Submit events with `SendInput`; a partial submission (injection blocked,
/// e.g. by an elevated window) is a backend error.
fn send_inputs(inputs: &[INPUT]) -> Result<(), RpcError> {
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        let err = unsafe { GetLastError() };
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            format!(
                "SendInput injected {sent}/{} events (win32 error {})",
                inputs.len(),
                err.0
            ),
        ));
    }
    Ok(())
}

/// Normalize an already-validated screen point over the virtual desktop.
fn normalized(x: i32, y: i32) -> Result<(i32, i32), RpcError> {
    let (vx, vy, vw, vh) = virtual_screen()?;
    Ok(win_input::normalize_abs(x, y, vx, vy, vw, vh))
}

/// The virtual desktop: bounding box of all monitors (`SM_*VIRTUALSCREEN`).
fn virtual_screen() -> Result<(i32, i32, i32, i32), RpcError> {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 {
            return Err(RpcError::new(
                codes::BACKEND_ERROR,
                format!("invalid virtual screen metrics ({w}x{h}+{x}+{y})"),
            ));
        }
        Ok((x, y, w, h))
    }
}

/// Validate an absolute screen point the same way the X11 backend does: with
/// a display id it must lie inside that monitor, without one inside the
/// virtual desktop.
fn resolve_point(display: Option<u64>, x: i32, y: i32) -> Result<(i32, i32), RpcError> {
    let inside = |dx: i32, dy: i32, w: u32, h: u32| {
        x >= dx && y >= dy && (x - dx) < w as i32 && (y - dy) < h as i32
    };
    match display {
        Some(id) => {
            let d = monitors()?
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
            let (vx, vy, vw, vh) = virtual_screen()?;
            if !inside(vx, vy, vw as u32, vh as u32) {
                return Err(RpcError::new(
                    codes::OUT_OF_BOUNDS,
                    format!("point {x},{y} is outside the screen"),
                ));
            }
        }
    }
    Ok((x, y))
}

/// All monitors as displays, in enumeration order (`EnumDisplayMonitors`).
fn monitors() -> Result<Vec<DisplayInfo>, RpcError> {
    let mut out: Vec<DisplayInfo> = Vec::new();
    unsafe {
        let ok = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitors),
            LPARAM(&mut out as *mut Vec<DisplayInfo> as isize),
        );
        if !ok.as_bool() && out.is_empty() {
            return Err(RpcError::new(
                codes::BACKEND_ERROR,
                format!(
                    "monitor enumeration failed (win32 error {})",
                    GetLastError().0
                ),
            ));
        }
    }
    if out.is_empty() {
        return Err(RpcError::new(codes::BACKEND_ERROR, "no monitors found"));
    }
    Ok(out)
}

unsafe extern "system" fn enum_monitors(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<DisplayInfo>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let r = info.rcMonitor;
        out.push(DisplayInfo {
            id: out.len() as u64,
            x: r.left,
            y: r.top,
            width: (r.right - r.left) as u32,
            height: (r.bottom - r.top) as u32,
            scale_factor: 1.0,
        });
    }
    BOOL(1)
}

/// Capture a virtual-desktop rectangle with GDI and return RGB8 pixels.
///
/// `BitBlt` copies the screen area into a compatible bitmap (including
/// layered windows via `CAPTUREBLT`), then `GetDIBits` reads it back as a
/// top-down 32bpp BGRA buffer that is converted to RGB8 for the shared JPEG
/// encoder. Every GDI object is released on all paths.
fn capture_region(x: i32, y: i32, width: u32, height: u32) -> Result<Vec<u8>, RpcError> {
    let err = |what: &str| -> RpcError {
        let e = unsafe { GetLastError() };
        RpcError::new(
            codes::BACKEND_ERROR,
            format!("{what} failed (win32 error {})", e.0),
        )
    };
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(err("GetDC"));
        }
        let result = capture_with_screen_dc(screen, x, y, width, height, &err);
        ReleaseDC(None, screen);
        result
    }
}

/// Capture body given a screen DC; owns the memory DC/bitmap lifetime.
unsafe fn capture_with_screen_dc(
    screen: HDC,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    err: &impl Fn(&str) -> RpcError,
) -> Result<Vec<u8>, RpcError> {
    unsafe {
        let mem = CreateCompatibleDC(Some(screen));
        if mem.is_invalid() {
            return Err(err("CreateCompatibleDC"));
        }
        let bitmap = CreateCompatibleBitmap(screen, width as i32, height as i32);
        if bitmap.is_invalid() {
            let _ = DeleteDC(mem);
            return Err(err("CreateCompatibleBitmap"));
        }
        let previous = SelectObject(mem, bitmap.into());
        let blit = BitBlt(
            mem,
            0,
            0,
            width as i32,
            height as i32,
            Some(screen),
            x,
            y,
            SRCCOPY | CAPTUREBLT,
        );
        let pixels = if blit.is_ok() {
            read_bgra(mem, bitmap, width, height, err)
        } else {
            Err(err("BitBlt"))
        };
        SelectObject(mem, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
        pixels
    }
}

/// Read a compatible bitmap back as a top-down 32bpp BGRA buffer (`GetDIBits`
/// with a negative `biHeight`) and convert to RGB8.
unsafe fn read_bgra(
    mem: HDC,
    bitmap: HBITMAP,
    width: u32,
    height: u32,
    err: &impl Fn(&str) -> RpcError,
) -> Result<Vec<u8>, RpcError> {
    unsafe {
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative height = top-down rows (GDI defaults to bottom-up).
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; width as usize * height as usize * 4];
        let copied = GetDIBits(
            mem,
            bitmap,
            0,
            height,
            Some(bgra.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        if copied != height as i32 {
            return Err(err("GetDIBits"));
        }
        Ok(bgra_to_rgb8(&bgra, width as usize * height as usize))
    }
}

/// Drop the alpha channel of a 32bpp BGRA buffer (premultiplied alpha is
/// irrelevant here — the alpha byte is discarded, RGB channels are kept).
fn bgra_to_rgb8(bgra: &[u8], pixels: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels * 3);
    for px in bgra.as_chunks::<4>().0.iter().take(pixels) {
        out.push(px[2]);
        out.push(px[1]);
        out.push(px[0]);
    }
    out
}
