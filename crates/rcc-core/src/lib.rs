//! rcc-core — transport-agnostic protocol types and shared logic for oddbeaker-rcc.
//!
//! M0 skeleton: defines the JSON-RPC 2.0 envelope and the v1 method names so
//! agent and client agree on the surface before any transport or platform
//! backend lands (M1). No external dependencies yet; serialization lands with
//! the transport in M1.
//!
//! See `protocol/PROTOCOL.md` for the canonical wire documentation.

/// v1 RPC method names (see protocol/PROTOCOL.md).
pub mod methods {
    /// Liveness/compatibility check.
    pub const PING: &str = "ping";
    /// List displays with id, bounds, scale factor.
    pub const LIST_DISPLAYS: &str = "list_displays";
    /// Capture a screenshot (JPEG/WebP frame + metadata).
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

/// JSON-RPC 2.0 request envelope (wire form finalized with the M1 transport).
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub jsonrpc: String,
    pub id: i64,
    pub method: String,
    pub params: Option<String>,
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub jsonrpc: String,
    pub id: i64,
    pub result: Option<String>,
    pub error: Option<RpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    pub data: Option<String>,
}

impl Request {
    pub fn new(id: i64, method: &str, params: Option<String>) -> Self {
        Self { jsonrpc: "2.0".into(), id, method: method.into(), params }
    }
}

impl Response {
    pub fn ok(id: i64, result: String) -> Self {
        Self { jsonrpc: "2.0".into(), id, result: Some(result), error: None }
    }

    pub fn err(id: i64, code: i32, message: &str) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcError { code, message: message.into(), data: None }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_envelope_is_jsonrpc_2_0() {
        let req = Request::new(1, methods::PING, None);
        assert_eq!(req.jsonrpc, "2.0");
        assert_eq!(req.method, "ping");
    }

    #[test]
    fn response_ok_and_err_are_mutually_exclusive() {
        let ok = Response::ok(1, "{}".into());
        assert!(ok.result.is_some() && ok.error.is_none());
        let err = Response::err(1, -32601, "method not found");
        let e = err.error.as_ref().unwrap();
        assert_eq!(e.code, -32601);
        assert!(err.result.is_none());
    }
}
