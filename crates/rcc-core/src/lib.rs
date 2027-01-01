//! rcc-core — transport-agnostic protocol types and shared logic for oddbeaker-rcc.
//!
//! Defines the JSON-RPC 2.0 envelope, the v1 method names, typed params/results
//! and the protocol error codes so agent and client agree on the wire surface.
//! No platform code and no transport code lives here; TLS/WebSocket framing is
//! in `rcc-transport`, platform backends in `rcc-agent`, the shared MCP
//! protocol core in [`mcp`].
//!
//! See `protocol/PROTOCOL.md` for the canonical wire documentation.

pub mod mcp;

use serde::{Deserialize, Serialize};

/// Protocol version reported by `ping` (semver-ish; additive = minor bump).
pub const PROTOCOL_VERSION: &str = "1.0";

/// v1 RPC method names (see protocol/PROTOCOL.md).
pub mod methods {
    /// Liveness/compatibility check.
    pub const PING: &str = "ping";
    /// List displays with id, bounds, scale factor.
    pub const LIST_DISPLAYS: &str = "list_displays";
    /// Capture a screenshot (JPEG frame + metadata).
    pub const SCREENSHOT: &str = "screenshot";
    /// Move the mouse cursor to absolute coordinates on a display.
    pub const MOUSE_MOVE: &str = "mouse_move";
    /// Press/release a mouse button at the current or given position.
    pub const MOUSE_CLICK: &str = "mouse_click";
    /// Double-click (left button).
    pub const MOUSE_DOUBLE_CLICK: &str = "mouse_double_click";
    /// Press-hold-move-release drag.
    pub const MOUSE_DRAG: &str = "mouse_drag";
    /// Scroll by delta in a direction.
    pub const SCROLL: &str = "scroll";
    /// Send a key event with optional modifiers.
    pub const KEY: &str = "key";
    /// Type a unicode string as if typed on a keyboard.
    pub const TYPE_TEXT: &str = "type_text";
}

/// JSON-RPC 2.0 error codes (standard) plus RCC protocol-specific codes in the
/// server-error range (-32000..-32099). See protocol/PROTOCOL.md §Errors.
pub mod codes {
    // Standard JSON-RPC 2.0 codes.
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;
    // RCC protocol-specific codes.
    /// Token missing/invalid; also used for connection-level rejection.
    pub const AUTH_FAILED: i32 = -32000;
    /// Requested display id does not exist.
    pub const UNKNOWN_DISPLAY: i32 = -32001;
    /// Coordinates/region fall outside the target display.
    pub const OUT_OF_BOUNDS: i32 = -32002;
    /// Screen capture or input injection backend failure.
    pub const BACKEND_ERROR: i32 = -32003;
    /// OS permission missing (e.g. macOS Screen Recording).
    pub const PERMISSION_DENIED: i32 = -32004;
    /// Method or capability not implemented on this platform/stage.
    pub const UNSUPPORTED: i32 = -32005;
}

/// JSON-RPC 2.0 request envelope. `id` is an integer in v1; params are a JSON
/// object (or absent for `ping`/`list_displays`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub id: i64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 response envelope. Exactly one of `result`/`error` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl Request {
    pub fn new(id: i64, method: &str, params: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params,
        }
    }

    /// Deserialize typed params, mapping failure to `INVALID_PARAMS`.
    pub fn params_as<T: serde::de::DeserializeOwned>(&self) -> Result<T, RpcError> {
        let value = self.params.clone().unwrap_or(serde_json::Value::Null);
        serde_json::from_value(value).map_err(invalid_params)
    }
}

impl Response {
    pub fn ok(id: i64, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: i64, code: i32, message: &str) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }

    pub fn from_error(id: i64, err: RpcError) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(err),
        }
    }
}

impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

impl From<serde_json::Error> for RpcError {
    fn from(e: serde_json::Error) -> Self {
        RpcError::new(codes::INTERNAL_ERROR, format!("serialization: {e}"))
    }
}

fn invalid_params(e: serde_json::Error) -> RpcError {
    RpcError::new(codes::INVALID_PARAMS, format!("invalid params: {e}"))
}

/// A display as reported by `list_displays`. Coordinates are absolute screen
/// coordinates of the display's top-left corner; `scale_factor` is 1.0 on X11 v1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

/// Result of `ping`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PingResult {
    pub version: String,
    pub agent: String,
}

/// Sub-rectangle of a display, in display-local pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Image formats. v1 implements `jpeg`; `webp` is reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Jpeg,
    Webp,
}

impl ImageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "jpeg",
            ImageFormat::Webp => "webp",
        }
    }
}

/// Params for `screenshot`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotParams {
    /// Display id; omitted = primary display.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<u64>,
    /// Sub-rectangle in display-local pixels; omitted = full display.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<Region>,
    /// Defaults to `jpeg`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<ImageFormat>,
    /// JPEG quality 1..=100; defaults to 80.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
}

/// Result of `screenshot`: encoded frame + metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotResult {
    pub display: u64,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub data_base64: String,
}

/// Mouse button for `mouse_click` / `mouse_drag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Middle,
    Right,
}

/// Scroll direction for `scroll`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Key-event direction for `key`; defaults to `tap` (press + release).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyDirection {
    Press,
    Release,
    Tap,
}

/// Keyboard modifier accepted by `key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

/// A point in absolute screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// Params for `mouse_move`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseMoveParams {
    /// Display id; omitted = primary display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<u64>,
    /// Absolute screen coordinates.
    pub x: i32,
    pub y: i32,
}

/// Params for `mouse_click`. Position omitted = current cursor position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseClickParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    /// Defaults to `left` (the documented wire shape marks it optional).
    #[serde(default)]
    pub button: MouseButton,
    /// Number of clicks (1 = single, 2 = double); defaults to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
}

/// Params for `mouse_double_click`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseDoubleClickParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
}

/// Params for `mouse_drag`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseDragParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<u64>,
    pub from: Point,
    pub to: Point,
    /// Defaults to `left`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button: Option<MouseButton>,
}

/// Params for `scroll`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScrollParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    /// Number of scroll clicks; must be > 0.
    pub delta: u32,
    pub direction: ScrollDirection,
}

/// Params for `key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyParams {
    /// Key name (X keysym name such as `Return`, `F1`, `space`) or a single character.
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<Vec<Modifier>>,
    /// Defaults to `tap`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<KeyDirection>,
}

/// Params for `type_text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeTextParams {
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_envelope_is_jsonrpc_2_0() {
        let req = Request::new(1, methods::PING, None);
        assert_eq!(req.jsonrpc, "2.0");
        assert_eq!(req.method, "ping");
        let wire = serde_json::to_string(&req).unwrap();
        assert_eq!(wire, r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
    }

    #[test]
    fn response_ok_and_err_are_mutually_exclusive() {
        let ok = Response::ok(1, json!({}));
        assert!(ok.result.is_some() && ok.error.is_none());
        let err = Response::err(1, codes::METHOD_NOT_FOUND, "method not found");
        let e = err.error.as_ref().unwrap();
        assert_eq!(e.code, -32601);
        assert!(err.result.is_none());
    }

    #[test]
    fn params_roundtrip_and_typed_deserialize() {
        let params = ScreenshotParams {
            display: Some(0),
            region: Some(Region {
                x: 1,
                y: 2,
                width: 30,
                height: 40,
            }),
            format: Some(ImageFormat::Jpeg),
            quality: Some(90),
        };
        let req = Request::new(
            7,
            methods::SCREENSHOT,
            Some(serde_json::to_value(&params).unwrap()),
        );
        let got: ScreenshotParams = req.params_as().unwrap();
        assert_eq!(got, params);
    }

    #[test]
    fn bad_params_map_to_invalid_params_code() {
        let req = Request::new(
            7,
            methods::SCREENSHOT,
            Some(json!({ "quality": "not-a-number" })),
        );
        let err = req.params_as::<ScreenshotParams>().unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
    }

    #[test]
    fn error_response_omits_null_fields_on_wire() {
        let resp = Response::err(3, codes::UNKNOWN_DISPLAY, "no such display");
        let wire = serde_json::to_string(&resp).unwrap();
        assert_eq!(
            wire,
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32001,"message":"no such display"}}"#
        );
    }
}
