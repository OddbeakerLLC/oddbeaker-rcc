//! macOS capture + input backend (CoreGraphics C API declared directly —
//! no bindings crate on the capture/input path).
//!
//! Phase A (compile-gated): the macos-latest CI leg builds and unit-tests the
//! pure logic; runtime behavior (TCC prompts, injection landing, capture
//! correctness, Retina scaling, scroll direction) is validated in Phase B on
//! real hardware. See docs/MACOS.md.
//!
//! Coordinate model: all RPC coordinates are **points** in the global display
//! space (what `CGDisplayBounds` and CGEvent use); `scale_factor` reports the
//! points→pixels ratio so Retina consumers can convert. Screenshots are
//! captured at native pixel resolution.

#![allow(clippy::too_many_arguments)] // C API shapes, not ours to redesign

use std::ffi::c_void;

use base64::Engine;
use rcc_core::{
    codes, DisplayInfo, KeyDirection, KeyParams, Modifier, MouseButton, MouseClickParams,
    MouseDoubleClickParams, MouseDragParams, MouseMoveParams, RpcError, ScreenshotParams,
    ScreenshotResult, ScrollDirection, ScrollParams, TypeTextParams,
};

use super::encode::{check_format, encode_jpeg};
use super::macos_keys;
use super::win_input;
use super::PlatformBackend;

// --- CoreGraphics / ApplicationServices C API -------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

const K_CG_HID_EVENT_TAP: u32 = 0;
// CGEventType mouse variants.
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
// CGMouseButton.
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
const K_CG_MOUSE_BUTTON_MIDDLE: u32 = 2;
// CGEventField: kCGMouseEventClickState.
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
// CGEventFlags.
const FLAG_SHIFT: u64 = 1 << 17; // kCGEventFlagMaskShift
const FLAG_CONTROL: u64 = 1 << 18; // kCGEventFlagMaskControl
const FLAG_ALT: u64 = 1 << 19; // kCGEventFlagMaskAlternate
const FLAG_COMMAND: u64 = 1 << 20; // kCGEventFlagMaskCommand
                                   // CGScrollEventUnit.
const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;
// CGBitmapInfo: kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big
// (memory byte order R, G, B, A).
const BITMAP_RGBA: u32 = 2 | (4 << 12);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreateMouseEvent(
        allocator: *const c_void,
        mouse_type: u32,
        position: CGPoint,
        mouse_button: u32,
    ) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(
        allocator: *const c_void,
        key_code: u16,
        key_down: bool,
    ) -> *mut c_void;
    fn CGEventKeyboardSetUnicodeString(
        event: *mut c_void,
        string_length: usize,
        string: *const u16,
    );
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: *mut c_void);
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> *mut c_void;
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut u32,
        display_count: *mut u32,
    ) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayPixelsWide(display: u32) -> usize;
    fn CGDisplayCreateImage(display: u32) -> *mut c_void;
    fn CGImageGetWidth(image: *mut c_void) -> usize;
    fn CGImageGetHeight(image: *mut c_void) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: u32,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(context: *mut c_void, rect: CGRect, image: *mut c_void);
    fn CGBitmapContextGetData(context: *mut c_void) -> *mut c_void;
    fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *mut c_void);
}

pub struct MacOsBackend;

impl PlatformBackend for MacOsBackend {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, RpcError> {
        Ok(displays()?
            .iter()
            .enumerate()
            .map(|(id, d)| display_info(d, id as u64))
            .collect())
    }

    fn screenshot(&self, params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError> {
        capture(params)
    }

    fn mouse_move(&self, params: &MouseMoveParams) -> Result<(), RpcError> {
        require_accessibility()?;
        let ds = displays()?;
        let (x, y) = resolve_point(&ds, params.display, params.x, params.y)?;
        let event = unsafe {
            CGEventCreateMouseEvent(
                std::ptr::null(),
                K_CG_EVENT_MOUSE_MOVED,
                CGPoint { x, y },
                K_CG_MOUSE_BUTTON_LEFT,
            )
        };
        post_event(event)
    }

    fn mouse_click(&self, params: &MouseClickParams) -> Result<(), RpcError> {
        require_accessibility()?;
        let ds = displays()?;
        let point = match (params.x, params.y) {
            (Some(x), Some(y)) => {
                let (x, y) = resolve_point(&ds, params.display, x, y)?;
                let event = unsafe {
                    CGEventCreateMouseEvent(
                        std::ptr::null(),
                        K_CG_EVENT_MOUSE_MOVED,
                        CGPoint { x, y },
                        K_CG_MOUSE_BUTTON_LEFT,
                    )
                };
                post_event(event)?;
                CGPoint { x, y }
            }
            // Position omitted: click at the current cursor position; the
            // position field of the posted event is ignored for clicks.
            _ => CGPoint { x: 0.0, y: 0.0 },
        };
        let button = params.button;
        let (down_type, up_type) = mouse_press_types(button);
        let count = params.count.unwrap_or(1).max(1);
        for click in 0..count {
            for event_type in [down_type, up_type] {
                let event = unsafe {
                    CGEventCreateMouseEvent(
                        std::ptr::null(),
                        event_type,
                        point,
                        mouse_button_number(button),
                    )
                };
                if !event.is_null() {
                    unsafe {
                        CGEventSetIntegerValueField(
                            event,
                            K_CG_MOUSE_EVENT_CLICK_STATE,
                            i64::from(click) + 1,
                        );
                    }
                }
                post_event(event)?;
            }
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
        require_accessibility()?;
        let ds = displays()?;
        let button = params.button.unwrap_or(MouseButton::Left);
        let (from_x, from_y) = resolve_point(&ds, params.display, params.from.x, params.from.y)?;
        let (to_x, to_y) = resolve_point(&ds, params.display, params.to.x, params.to.y)?;
        let (down_type, up_type) = mouse_press_types(button);
        let dragged_type = mouse_dragged_type(button);
        let number = mouse_button_number(button);

        let down = unsafe {
            CGEventCreateMouseEvent(
                std::ptr::null(),
                down_type,
                CGPoint {
                    x: from_x,
                    y: from_y,
                },
                number,
            )
        };
        post_event(down)?;
        let drag = unsafe {
            CGEventCreateMouseEvent(
                std::ptr::null(),
                dragged_type,
                CGPoint { x: to_x, y: to_y },
                number,
            )
        };
        post_event(drag)?;
        let up = unsafe {
            CGEventCreateMouseEvent(
                std::ptr::null(),
                up_type,
                CGPoint { x: to_x, y: to_y },
                number,
            )
        };
        post_event(up)
    }

    fn scroll(&self, params: &ScrollParams) -> Result<(), RpcError> {
        require_accessibility()?;
        let ds = displays()?;
        if let (Some(x), Some(y)) = (params.x, params.y) {
            let (x, y) = resolve_point(&ds, params.display, x, y)?;
            let event = unsafe {
                CGEventCreateMouseEvent(
                    std::ptr::null(),
                    K_CG_EVENT_MOUSE_MOVED,
                    CGPoint { x, y },
                    K_CG_MOUSE_BUTTON_LEFT,
                )
            };
            post_event(event)?;
        }
        // One line event per click, mirroring the X11 button loop. Sign
        // convention (positive = up/right) is a Phase B validation item.
        let (wheel1, wheel2) = match params.direction {
            ScrollDirection::Up => (1, 0),
            ScrollDirection::Down => (-1, 0),
            ScrollDirection::Right => (0, 1),
            ScrollDirection::Left => (0, -1),
        };
        for _ in 0..params.delta.max(1) {
            let event = unsafe {
                CGEventCreateScrollWheelEvent2(
                    std::ptr::null(),
                    K_CG_SCROLL_EVENT_UNIT_LINE,
                    2, // wheelCount: vertical + horizontal axes
                    wheel1,
                    wheel2,
                    0,
                )
            };
            post_event(event)?;
        }
        Ok(())
    }

    fn key(&self, params: &KeyParams) -> Result<(), RpcError> {
        require_accessibility()?;
        let direction = params.direction.unwrap_or(KeyDirection::Tap);
        let mut flags = modifier_flags(params.modifiers.as_deref());

        // Named key or single character on the US layout; anything else falls
        // back to the Unicode-string event path (layout-independent).
        let keycode = match macos_keys::keycode_for_named_key(&params.key) {
            Some(code) => Some((code, false)),
            None => {
                let mut chars = params.key.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => macos_keys::keycode_for_char(c),
                    _ => None,
                }
            }
        };

        match keycode {
            Some((keycode, needs_shift)) => {
                if needs_shift {
                    flags |= FLAG_SHIFT;
                }
                if direction != KeyDirection::Release {
                    post_event(key_event(keycode, true, flags)?)?;
                }
                if direction != KeyDirection::Press {
                    post_event(key_event(keycode, false, flags)?)?;
                }
            }
            None => {
                // Single character outside the US layout: type it through the
                // Unicode-string path with the requested modifiers attached.
                // (Multi-char names already failed the named-key lookup above.)
                let mut chars = params.key.chars();
                let c = match (chars.next(), chars.next()) {
                    (Some(c), None) => c,
                    _ => {
                        return Err(RpcError::new(
                            codes::INVALID_PARAMS,
                            format!(
                                "unknown key name {:?}; use a macOS key name (e.g. Return, F1) or a single character",
                                params.key
                            ),
                        ))
                    }
                };
                if direction != KeyDirection::Release {
                    post_event(unicode_key_event(c, true, flags)?)?;
                }
                if direction != KeyDirection::Press {
                    post_event(unicode_key_event(c, false, flags)?)?;
                }
            }
        }
        Ok(())
    }

    fn type_text(&self, params: &TypeTextParams) -> Result<(), RpcError> {
        require_accessibility()?;
        // One Unicode-string keyboard event per character: layout-independent
        // (arbitrary text, like Windows KEYEVENTF_UNICODE), no keymap needed.
        for ch in params.text.chars() {
            post_event(unicode_key_event(ch, true, 0)?)?;
            post_event(unicode_key_event(ch, false, 0)?)?;
        }
        Ok(())
    }
}

/// Warn at startup when TCC permissions the backend needs are missing. The
/// daemon still runs: every input/screenshot call returns `PERMISSION_DENIED`
/// until the operator grants the permissions.
pub fn check_tcc_permissions() {
    if !accessibility_ok() {
        eprintln!(
            "rcc-agent: WARNING: Accessibility permission not granted (System Settings > \
             Privacy & Security > Accessibility); input injection will be rejected with \
             PERMISSION_DENIED until granted"
        );
    }
    if !screen_capture_ok() {
        eprintln!(
            "rcc-agent: WARNING: Screen Recording permission not granted (System Settings > \
             Privacy & Security > Screen Recording); screenshots will be rejected with \
             PERMISSION_DENIED until granted"
        );
    }
}

fn accessibility_ok() -> bool {
    unsafe { AXIsProcessTrusted() }
}

fn screen_capture_ok() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

fn require_accessibility() -> Result<(), RpcError> {
    if accessibility_ok() {
        Ok(())
    } else {
        Err(RpcError::new(
            codes::PERMISSION_DENIED,
            "Accessibility permission not granted (System Settings > Privacy & Security > \
             Accessibility); grant it to the terminal/launchd context running rcc-agent",
        ))
    }
}

fn require_screen_capture() -> Result<(), RpcError> {
    if screen_capture_ok() {
        Ok(())
    } else {
        Err(RpcError::new(
            codes::PERMISSION_DENIED,
            "Screen Recording permission not granted (System Settings > Privacy & Security > \
             Screen Recording); grant it to the terminal/launchd context running rcc-agent",
        ))
    }
}

struct MacDisplay {
    id: u32,
    bounds: CGRect,
    pixels_wide: usize,
}

/// Active displays, ordered left-to-right/top-to-bottom so display ids are
/// stable across calls (CG gives no ordering guarantee).
fn displays() -> Result<Vec<MacDisplay>, RpcError> {
    let mut ids = [0u32; 32];
    let mut count = 0u32;
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 {
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            format!("CGGetActiveDisplayList failed with CGError {err}"),
        ));
    }
    let mut out: Vec<MacDisplay> = ids[..count as usize]
        .iter()
        .map(|&id| MacDisplay {
            id,
            bounds: unsafe { CGDisplayBounds(id) },
            pixels_wide: unsafe { CGDisplayPixelsWide(id) },
        })
        .collect();
    if out.is_empty() {
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            "no active displays found",
        ));
    }
    out.sort_by(|a, b| {
        a.bounds
            .origin
            .x
            .total_cmp(&b.bounds.origin.x)
            .then(a.bounds.origin.y.total_cmp(&b.bounds.origin.y))
    });
    Ok(out)
}

fn display_info(d: &MacDisplay, id: u64) -> DisplayInfo {
    let width = d.bounds.size.width.max(1.0);
    let height = d.bounds.size.height.max(1.0);
    DisplayInfo {
        id,
        x: d.bounds.origin.x as i32,
        y: d.bounds.origin.y as i32,
        width: width as u32,
        height: height as u32,
        scale_factor: d.pixels_wide as f64 / width,
    }
}

/// Validate and convert an absolute screen point (points) for input.
/// With a display id the point must lie inside that display; without one it
/// must lie inside the union of all displays (the global desktop).
fn resolve_point(
    ds: &[MacDisplay],
    display: Option<u64>,
    x: i32,
    y: i32,
) -> Result<(f64, f64), RpcError> {
    let (fx, fy) = (f64::from(x), f64::from(y));
    match display {
        Some(id) => {
            let d = ds.get(id as usize).ok_or_else(|| {
                RpcError::new(codes::UNKNOWN_DISPLAY, format!("no display with id {id}"))
            })?;
            let inside = fx >= d.bounds.origin.x
                && fy >= d.bounds.origin.y
                && fx < d.bounds.origin.x + d.bounds.size.width
                && fy < d.bounds.origin.y + d.bounds.size.height;
            if !inside {
                return Err(RpcError::new(
                    codes::OUT_OF_BOUNDS,
                    format!(
                        "point {x},{y} is outside display {id} ({:.0}x{:.0}+{:.0}+{:.0})",
                        d.bounds.size.width,
                        d.bounds.size.height,
                        d.bounds.origin.x,
                        d.bounds.origin.y
                    ),
                ));
            }
        }
        None => {
            let Some((min_x, min_y, max_x, max_y)) =
                ds.iter().fold(None::<(f64, f64, f64, f64)>, |acc, d| {
                    let (ax0, ay0, ax1, ay1) = acc.unwrap_or((
                        f64::INFINITY,
                        f64::INFINITY,
                        f64::NEG_INFINITY,
                        f64::NEG_INFINITY,
                    ));
                    Some((
                        ax0.min(d.bounds.origin.x),
                        ay0.min(d.bounds.origin.y),
                        ax1.max(d.bounds.origin.x + d.bounds.size.width),
                        ay1.max(d.bounds.origin.y + d.bounds.size.height),
                    ))
                })
            else {
                return Err(RpcError::new(codes::BACKEND_ERROR, "no active displays"));
            };
            if fx < min_x || fy < min_y || fx >= max_x || fy >= max_y {
                return Err(RpcError::new(
                    codes::OUT_OF_BOUNDS,
                    format!("point {x},{y} is outside the screen"),
                ));
            }
        }
    }
    Ok((fx, fy))
}

fn mouse_press_types(button: MouseButton) -> (u32, u32) {
    match button {
        MouseButton::Left => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_EVENT_LEFT_MOUSE_UP),
        MouseButton::Right => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_EVENT_RIGHT_MOUSE_UP),
        MouseButton::Middle => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_EVENT_OTHER_MOUSE_UP),
    }
}

fn mouse_dragged_type(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => K_CG_EVENT_LEFT_MOUSE_DRAGGED,
        MouseButton::Right => K_CG_EVENT_RIGHT_MOUSE_DRAGGED,
        MouseButton::Middle => K_CG_EVENT_OTHER_MOUSE_DRAGGED,
    }
}

fn mouse_button_number(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => K_CG_MOUSE_BUTTON_LEFT,
        MouseButton::Right => K_CG_MOUSE_BUTTON_RIGHT,
        MouseButton::Middle => K_CG_MOUSE_BUTTON_MIDDLE,
    }
}

fn modifier_flags(modifiers: Option<&[Modifier]>) -> u64 {
    modifiers.unwrap_or(&[]).iter().fold(0u64, |flags, m| {
        flags
            | match m {
                Modifier::Shift => FLAG_SHIFT,
                Modifier::Ctrl => FLAG_CONTROL,
                Modifier::Alt => FLAG_ALT,
                Modifier::Super => FLAG_COMMAND, // Cmd is the macOS super key
            }
    })
}

/// Post one event and release it. A null event (allocation failure) is a
/// backend error; posting itself never fails (events without the Accessibility
/// permission are silently dropped by the OS, which the permission gate above
/// turns into an explicit `PERMISSION_DENIED` instead).
fn post_event(event: *mut c_void) -> Result<(), RpcError> {
    if event.is_null() {
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            "CGEvent creation failed",
        ));
    }
    unsafe {
        CGEventPost(K_CG_HID_EVENT_TAP, event);
        CFRelease(event);
    }
    Ok(())
}

fn key_event(keycode: u16, down: bool, flags: u64) -> Result<*mut c_void, RpcError> {
    let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), keycode, down) };
    if event.is_null() {
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            "CGEventCreateKeyboardEvent failed",
        ));
    }
    if flags != 0 {
        unsafe { CGEventSetFlags(event, flags) };
    }
    Ok(event)
}

/// Keyboard event carrying an arbitrary Unicode scalar (surrogate pairs
/// included) instead of a virtual keycode.
fn unicode_key_event(c: char, down: bool, flags: u64) -> Result<*mut c_void, RpcError> {
    let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 0, down) };
    if event.is_null() {
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            "CGEventCreateKeyboardEvent failed",
        ));
    }
    let mut units = [0u16; 2];
    let len = c.encode_utf16(&mut units).len();
    unsafe { CGEventKeyboardSetUnicodeString(event, len, units.as_ptr()) };
    if flags != 0 {
        unsafe { CGEventSetFlags(event, flags) };
    }
    Ok(event)
}

fn capture(params: &ScreenshotParams) -> Result<ScreenshotResult, RpcError> {
    check_format(params.format)?;
    require_screen_capture()?;
    let ds = displays()?;

    let display_id = params.display.unwrap_or(0);
    let d = ds.get(display_id as usize).ok_or_else(|| {
        RpcError::new(
            codes::UNKNOWN_DISPLAY,
            format!("no display with id {display_id}"),
        )
    })?;
    let info = display_info(d, display_id);
    let region = win_input::resolve_region(&info, params.region.clone())?;

    let image = unsafe { CGDisplayCreateImage(d.id) };
    if image.is_null() {
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            "CGDisplayCreateImage failed (Screen Recording permission may be missing)",
        ));
    }
    let image_width = unsafe { CGImageGetWidth(image) };
    let image_height = unsafe { CGImageGetHeight(image) };

    // Draw the display image into an RGBA bitmap context, then crop in Rust.
    let (rx, ry, rw, rh) =
        macos_keys::region_to_pixels(region, info.scale_factor, image_width, image_height);
    let space = unsafe { CGColorSpaceCreateDeviceRGB() };
    let context = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            image_width,
            image_height,
            8,
            image_width * 4,
            space,
            BITMAP_RGBA,
        )
    };
    if context.is_null() {
        unsafe { CFRelease(image) };
        if !space.is_null() {
            unsafe { CFRelease(space) };
        }
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            "CGBitmapContextCreate failed",
        ));
    }
    unsafe {
        CGContextDrawImage(
            context,
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: image_width as f64,
                    height: image_height as f64,
                },
            },
            image,
        );
    }
    let data = unsafe { CGBitmapContextGetData(context) };
    if data.is_null() {
        unsafe {
            CFRelease(context);
            CFRelease(image);
            CFRelease(space);
        }
        return Err(RpcError::new(
            codes::BACKEND_ERROR,
            "CGContextGetData failed",
        ));
    }
    let full: &[u8] =
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), image_width * image_height * 4) };

    // The bitmap context's origin is bottom-left, so memory row 0 is the
    // bottom of the image; walk the region's rows bottom-to-top to emit
    // top-down RGB like the other backends.
    let stride = image_width * 4;
    let mut rgb = Vec::with_capacity(rw * rh * 3);
    for buffer_row in (image_height - ry - rh..image_height - ry).rev() {
        let row = &full[buffer_row * stride + rx * 4..buffer_row * stride + (rx + rw) * 4];
        for px in row.as_chunks::<4>().0 {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }
    }

    unsafe {
        CFRelease(context);
        CFRelease(image);
        CFRelease(space);
    }

    let quality = params.quality.unwrap_or(80);
    let jpeg = encode_jpeg(&rgb, rw as u32, rh as u32, quality)?;
    Ok(ScreenshotResult {
        display: display_id,
        format: "jpeg".to_string(),
        width: rw as u32,
        height: rh as u32,
        scale_factor: info.scale_factor,
        data_base64: base64::engine::general_purpose::STANDARD.encode(jpeg),
    })
}
