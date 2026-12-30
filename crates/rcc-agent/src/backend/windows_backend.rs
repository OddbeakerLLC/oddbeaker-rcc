//! Windows input backend (SendInput).
//!
//! Mouse + keyboard injection via `SendInput`, mirroring the Linux/X11
//! backend's behavior: absolute screen coordinates, bounds-checked against
//! the target display (or the whole virtual desktop when no display is
//! given), the same named-key surface, and the same error codes. Screen
//! capture stays `UNSUPPORTED` until the Windows capture milestone.
//!
//! Coordinates are normalized over the **virtual desktop** (the bounding box
//! of all monitors, `SM_*VIRTUALSCREEN`) using `MOUSEEVENTF_VIRTUALDESK`, so
//! multi-monitor setups behave like the X11 root screen. `type_text` injects
//! UTF-16 code units via `KEYEVENTF_UNICODE` (layout-independent); `key`
//! resolves single characters through `VkKeyScanW` so punctuation follows the
//! active keyboard layout, like the X11 backend follows the server keymap.

use rcc_core::{
    codes, DisplayInfo, KeyDirection, KeyParams, Modifier, MouseButton, MouseClickParams,
    MouseDoubleClickParams, MouseDragParams, MouseMoveParams, RpcError, ScreenshotParams,
    ScreenshotResult, ScrollDirection, ScrollParams, TypeTextParams,
};
use windows::core::BOOL;
use windows::Win32::Foundation::{GetLastError, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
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

use super::win_input::{self, WHEEL_DELTA};
use super::PlatformBackend;

pub struct WindowsBackend;

impl PlatformBackend for WindowsBackend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError> {
        monitors()
    }

    fn screenshot(&self, _params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError> {
        Err(RpcError::new(
            codes::UNSUPPORTED,
            "screenshot is not implemented on Windows yet (capture lands with the Windows capture milestone)",
        ))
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
