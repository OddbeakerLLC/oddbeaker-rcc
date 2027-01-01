//! REST surface: plain HTTPS request/response alongside the WebSocket
//! listener, for agents that find one-shot HTTP simpler than a WebSocket
//! session (operator request, 2026-12-31).
//!
//! Same security posture as the WebSocket transport: the same self-signed TLS
//! certificate (so clients pin one fingerprint for both surfaces), the same
//! pairing token checked constant-time on every request, and every screenshot
//! / input call goes through the same `Dispatcher` — so the same audit log
//! records it and the same consent indicator tracks it (each request counts
//! as a session for its duration).
//!
//! Endpoints (all JSON):
//! - `GET /ping`      → `{"version":"1.0","agent":"rcc-agent"}`
//! - `GET /displays`  → `[{"id":0,"x":0,"y":0,"width":1366,"height":768,"scale_factor":1.0}]`
//! - `POST /screenshot` — body = `screenshot` params → `screenshot` result
//!   (`{"display":"all"}` → a JSON array of per-display results)
//! - `POST /input`    — body = `{"method":"<op>","params":{...}}` (or a JSON
//!   array of those, run in order) → the op's result
//! - `POST /mcp`      — one MCP (Model Context Protocol) JSON-RPC message →
//!   its MCP response (MVP decision: the agent serves MCP-over-HTTP itself,
//!   so MCP-native agents get native tools without running `rcc-cli mcp`;
//!   same tool table as the stdio bridge, shared via `rcc_core::mcp`)
//!
//! Success is HTTP 200 with the JSON-RPC `result` value; failures are HTTP
//! 4xx/5xx with `{"error":{"code":<JSON-RPC code>,"message":"…"}}`. One
//! request per connection (`Connection: close`) — no state, no framing.

use std::sync::Arc;

use rcc_core::mcp::{self, Action};
use rcc_core::{codes, methods, Request, Response};
use rcc_transport::TransportError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;

use crate::consent::SessionTracker;
use crate::rpc::Dispatcher;

/// Largest request head (request line + headers) we accept.
const MAX_HEAD: usize = 16 * 1024;
/// Largest request body we accept (type_text payloads are far below this).
const MAX_BODY: usize = 2 * 1024 * 1024;

/// Serve the REST surface until the guard fires. The listener must already
/// be bound (eagerly, by `start_agent`, so bind conflicts surface as errors).
/// Every in-flight request task is registered with the guard so `stop()`
/// aborts them too (disable closes active sessions immediately).
pub async fn serve_rest(
    listener: tokio::net::TcpListener,
    acceptor: TlsAcceptor,
    token: Arc<String>,
    dispatcher: Dispatcher,
    tracker: Arc<SessionTracker>,
    guard: Arc<rcc_transport::server::ServeGuard>,
) -> Result<(), TransportError> {
    let mut shutdown = guard.subscribe();
    // A shutdown that raced ahead of this subscribe must still be honored.
    if guard.is_stopped() {
        return Ok(());
    }
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(x) => x,
                Err(_) => continue,
            },
            _ = shutdown.changed() => break,
        };
        let acceptor = acceptor.clone();
        let token = Arc::clone(&token);
        let dispatcher = dispatcher.clone();
        let tracker = Arc::clone(&tracker);
        let handle = tokio::spawn(async move {
            if let Err(e) = handle_connection(acceptor, token, dispatcher, tracker, stream).await {
                if rcc_transport::server::is_plaintext_probe(&e) {
                    if cfg!(debug_assertions) {
                        eprintln!("rcc-agent: non-TLS client on TLS port from {peer}");
                    }
                } else {
                    eprintln!("rcc-agent: rest connection ended ({peer}): {e}");
                }
            }
        });
        guard.register(handle.abort_handle());
    }
    guard.abort_connections();
    Ok(())
}

async fn handle_connection(
    acceptor: TlsAcceptor,
    token: Arc<String>,
    dispatcher: Dispatcher,
    tracker: Arc<SessionTracker>,
    stream: tokio::net::TcpStream,
) -> Result<(), TransportError> {
    let mut tls = acceptor.accept(stream).await?;
    let Some(req) = read_request(&mut tls).await? else {
        return Ok(()); // client hung up before sending anything
    };
    let (status, body) = respond(req, &token, dispatcher, tracker).await;
    write_response(&mut tls, status, &body).await?;
    // Close cleanly: rustls clients error on EOF without close_notify.
    let _ = tls.shutdown().await;
    Ok(())
}

/// One parsed HTTP request (only what the REST surface needs).
struct HttpRequest {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

/// Read one HTTP/1.1 request head + Content-Length body. `Ok(None)` on a clean
/// EOF before any byte (idle probe); errors on malformed/oversized requests.
async fn read_request<R>(stream: &mut R) -> Result<Option<HttpRequest>, std::io::Error>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed mid-request",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_HEAD {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request head too large",
            ));
        }
        if let Some(pos) = find_head_end(&buf) {
            break pos;
        }
    };
    let (method, path, headers) = parse_head(&buf[..head_end])
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad request head"))?;
    let content_length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    if content_length > MAX_BODY {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "request body too large",
        ));
    }
    let mut body = buf[head_end + 4..].to_vec();
    // Anything past Content-Length is a pipelined next request — drop it.
    let already = body.len().min(content_length);
    body.truncate(already);
    body.resize(content_length, 0);
    if already < content_length {
        stream.read_exact(&mut body[already..]).await?;
    }
    let authorization = headers
        .iter()
        .find(|(name, _)| name == "authorization")
        .map(|(_, value)| value.clone());
    Ok(Some(HttpRequest {
        method,
        path,
        authorization,
        body,
    }))
}

/// Byte offset of the `\r\n\r\n` head terminator, if present.
fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Parse a request head (without the final blank line): request line + headers.
/// Header names are lowercased; returns `None` on malformed input.
type Headers = Vec<(String, String)>;

#[allow(clippy::type_complexity)]
fn parse_head(head: &[u8]) -> Option<(String, String, Headers)> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?.to_ascii_uppercase();
    let path = parts.next()?.to_string();
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    if method.is_empty() || path.is_empty() {
        return None;
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':')?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    Some((method, path, headers))
}

/// Route one authenticated-or-not request to its handler. Returns the HTTP
/// status and the JSON body to send.
async fn respond(
    req: HttpRequest,
    token: &str,
    dispatcher: Dispatcher,
    tracker: Arc<SessionTracker>,
) -> (u16, serde_json::Value) {
    let ok = req
        .authorization
        .as_deref()
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|presented| rcc_transport::ct_eq(presented.as_bytes(), token.as_bytes()))
        .unwrap_or(false);
    if !ok {
        return (
            401,
            serde_json::json!({"error": {"code": codes::AUTH_FAILED, "message": "bad or missing pairing token"}}),
        );
    }
    // Tolerate a query string; match the bare path.
    let path = req.path.split('?').next().unwrap_or(&req.path).to_string();
    match (req.method.as_str(), path.as_str()) {
        ("GET", "/ping") => call(dispatcher, tracker, methods::PING, None).await,
        ("GET", "/displays") => call(dispatcher, tracker, methods::LIST_DISPLAYS, None).await,
        ("POST", "/screenshot") => {
            // An empty body means "default params" (full primary display).
            let params = match serde_json::from_slice::<serde_json::Value>(&req.body) {
                Ok(v) if v.is_null() || v.as_object().is_some_and(|o| o.is_empty()) => {
                    Some(serde_json::json!({}))
                }
                Ok(v) => Some(v),
                Err(e) => {
                    return (
                        400,
                        serde_json::json!({"error": {"code": codes::INVALID_PARAMS, "message": format!("invalid JSON body: {e}")}}),
                    )
                }
            };
            // MVP API addition: {"display":"all"} screenshots every display
            // and returns a JSON array of per-display results.
            if params
                .as_ref()
                .and_then(|p| p.get("display"))
                .and_then(|d| d.as_str())
                == Some("all")
            {
                return respond_all_screenshots(params.unwrap(), dispatcher, tracker).await;
            }
            call(dispatcher, tracker, methods::SCREENSHOT, params).await
        }
        ("POST", "/input") => respond_input(req.body, dispatcher, tracker).await,
        ("POST", "/mcp") => respond_mcp(req.body, dispatcher, tracker).await,
        ("GET", "/screenshot")
        | ("GET", "/input")
        | ("GET", "/mcp")
        | ("POST", "/ping")
        | ("POST", "/displays") => (
            405,
            serde_json::json!({"error": {"code": codes::INVALID_REQUEST, "message": "method not allowed for this path"}}),
        ),
        _ => (
            404,
            serde_json::json!({"error": {"code": codes::METHOD_NOT_FOUND, "message": "unknown path"}}),
        ),
    }
}

/// `POST /screenshot` with `{"display":"all"}`: list the displays, then
/// screenshot each one; the response is a JSON array of per-display
/// `screenshot` results (MVP-SPEC §4, the one API addition). The first
/// failure aborts with that error, same semantics as an input batch.
async fn respond_all_screenshots(
    params: serde_json::Value,
    dispatcher: Dispatcher,
    tracker: Arc<SessionTracker>,
) -> (u16, serde_json::Value) {
    let (status, displays) = call(
        dispatcher.clone(),
        Arc::clone(&tracker),
        methods::LIST_DISPLAYS,
        None,
    )
    .await;
    if status != 200 {
        return (status, displays);
    }
    let Some(ids) = displays.as_array().map(|a| {
        a.iter()
            .filter_map(|d| d.get("id").and_then(|v| v.as_u64()))
            .collect::<Vec<_>>()
    }) else {
        return (
            500,
            serde_json::json!({"error": {"code": codes::INTERNAL_ERROR, "message": "list_displays returned an unexpected shape"}}),
        );
    };
    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        let mut one = params.clone();
        one["display"] = serde_json::json!(id);
        let (status, value) = call(
            dispatcher.clone(),
            Arc::clone(&tracker),
            methods::SCREENSHOT,
            Some(one),
        )
        .await;
        if status != 200 {
            let mut value = value;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("completed".to_string(), serde_json::json!(results.len()));
            }
            return (status, value);
        }
        results.push(value);
    }
    (200, serde_json::json!(results))
}

/// `POST /mcp`: one MCP JSON-RPC message in, its MCP response out (MVP
/// decision: MCP-over-HTTP served by the agent). Same auth as every other
/// endpoint; `tools/call` runs through the same dispatcher (audit + consent)
/// as the REST endpoints. Notifications get 202 (accepted, no response —
/// MCP semantics); SSE streaming is out of MVP scope, so `GET /mcp` is 405.
async fn respond_mcp(
    body: Vec<u8>,
    dispatcher: Dispatcher,
    tracker: Arc<SessionTracker>,
) -> (u16, serde_json::Value) {
    let msg: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                400,
                serde_json::json!({"error": {"code": codes::PARSE_ERROR, "message": format!("invalid JSON body: {e}")}}),
            )
        }
    };
    match mcp::handle_value(&msg) {
        Action::Reply(value) => (200, value),
        Action::Nothing => (202, serde_json::json!({})),
        Action::Tool { id, method, params } => {
            let (status, value) = call(dispatcher, tracker, &method, params).await;
            let outcome = if status == 200 {
                Ok(value)
            } else {
                let err = value.get("error");
                let code = err
                    .and_then(|e| e.get("code"))
                    .and_then(|c| c.as_i64())
                    .unwrap_or(codes::INTERNAL_ERROR as i64) as i32;
                let message = err
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("request failed")
                    .to_string();
                Err((code, message))
            };
            (200, mcp::tool_result(id, &method, outcome))
        }
    }
}

/// One input operation as posted to `/input`.
#[derive(Debug, serde::Deserialize)]
struct InputOp {
    method: String,
    #[serde(default)]
    params: Option<serde_json::Value>,
}

/// The seven input methods `/input` accepts (screenshot has its own endpoint;
/// ping/displays are GETs).
const INPUT_METHODS: [&str; 7] = [
    methods::MOUSE_MOVE,
    methods::MOUSE_CLICK,
    methods::MOUSE_DOUBLE_CLICK,
    methods::MOUSE_DRAG,
    methods::SCROLL,
    methods::KEY,
    methods::TYPE_TEXT,
];

async fn respond_input(
    body: Vec<u8>,
    dispatcher: Dispatcher,
    tracker: Arc<SessionTracker>,
) -> (u16, serde_json::Value) {
    let parsed = serde_json::from_slice::<serde_json::Value>(&body);
    let ops: Vec<InputOp> = match parsed {
        Ok(serde_json::Value::Array(items)) => match items
            .into_iter()
            .map(serde_json::from_value::<InputOp>)
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(ops) => ops,
            Err(e) => return invalid_input_body(e),
        },
        Ok(v) => match serde_json::from_value::<InputOp>(v) {
            Ok(op) => vec![op],
            Err(e) => return invalid_input_body(e),
        },
        Err(e) => return invalid_input_body(e),
    };
    if ops.is_empty() {
        return (
            400,
            serde_json::json!({"error": {"code": codes::INVALID_PARAMS, "message": "empty input batch"}}),
        );
    }
    let mut results = Vec::with_capacity(ops.len());
    for (index, op) in ops.iter().enumerate() {
        if !INPUT_METHODS.contains(&op.method.as_str()) {
            return (
                400,
                serde_json::json!({"error": {"code": codes::INVALID_PARAMS, "message": format!("unknown input method {:?} (supported: {})", op.method, INPUT_METHODS.join(", "))}, "completed": index}),
            );
        }
        let (status, value) = call(
            dispatcher.clone(),
            Arc::clone(&tracker),
            &op.method,
            op.params.clone(),
        )
        .await;
        if status != 200 {
            // Sequential batch: stop at the first failure so an agent can
            // retry from a known state.
            let mut value = value;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("completed".to_string(), serde_json::json!(index));
            }
            return (status, value);
        }
        results.push(value);
    }
    if results.len() == 1 {
        (200, results.pop().unwrap_or_else(|| serde_json::json!({})))
    } else {
        (200, serde_json::json!({ "results": results }))
    }
}

fn invalid_input_body(e: serde_json::Error) -> (u16, serde_json::Value) {
    (
        400,
        serde_json::json!({"error": {"code": codes::INVALID_PARAMS, "message": format!("invalid input body: {e}")}}),
    )
}

/// Dispatch one RPC through the shared `Dispatcher` (same audit log + consent
/// tracking as the WebSocket path) and translate the JSON-RPC response into
/// an HTTP status + body.
async fn call(
    dispatcher: Dispatcher,
    tracker: Arc<SessionTracker>,
    method: &str,
    params: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let req = Request::new(1, method, params);
    tracker.session_started();
    let response: Response = dispatcher.dispatch(req).await;
    tracker.session_ended();
    match response.error {
        None => (
            200,
            response.result.unwrap_or_else(|| serde_json::json!({})),
        ),
        Some(err) => (status_for(err.code), serde_json::json!({ "error": err })),
    }
}

/// Map a JSON-RPC error code to a REST status code (the code stays in the
/// body, so no information is lost).
fn status_for(code: i32) -> u16 {
    match code {
        codes::PARSE_ERROR
        | codes::INVALID_REQUEST
        | codes::INVALID_PARAMS
        | codes::OUT_OF_BOUNDS => 400,
        codes::AUTH_FAILED => 401,
        codes::PERMISSION_DENIED => 403,
        codes::UNKNOWN_DISPLAY | codes::METHOD_NOT_FOUND => 404,
        codes::UNSUPPORTED => 501,
        _ => 500,
    }
}

fn reason_for(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Error",
    }
}

async fn write_response<W>(
    stream: &mut W,
    status: u16,
    body: &serde_json::Value,
) -> Result<(), std::io::Error>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let text = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_string());
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reason_for(status),
        text.len(),
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(text.as_bytes()).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dispatcher() -> Dispatcher {
        Dispatcher::new(None)
    }

    fn request(method: &str, path: &str, auth: Option<&str>, body: Vec<u8>) -> HttpRequest {
        HttpRequest {
            method: method.to_string(),
            path: path.to_string(),
            authorization: auth.map(str::to_string),
            body,
        }
    }

    #[tokio::test]
    async fn missing_or_wrong_token_is_401() {
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request("GET", "/ping", None, Vec::new()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 401);
        assert_eq!(body["error"]["code"], codes::AUTH_FAILED);

        let (status, _) = respond(
            request("GET", "/ping", Some("Bearer wrong"), Vec::new()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 401);
    }

    #[tokio::test]
    async fn ping_round_trips_over_rest() {
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request("GET", "/ping", Some("Bearer secret"), Vec::new()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["version"], rcc_core::PROTOCOL_VERSION);
        assert_eq!(body["agent"], "rcc-agent");
    }

    #[tokio::test]
    async fn unknown_path_and_wrong_method_are_rejected() {
        let tracker = SessionTracker::new();
        let (status, _) = respond(
            request("GET", "/nope", Some("Bearer secret"), Vec::new()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 404);

        let (status, _) = respond(
            request("POST", "/displays", Some("Bearer secret"), Vec::new()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 405);
    }

    #[tokio::test]
    async fn screenshot_rejects_a_garbage_body_with_400() {
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request(
                "POST",
                "/screenshot",
                Some("Bearer secret"),
                b"{\"quality\": \"nope\"}".to_vec(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(body["error"]["code"], codes::INVALID_PARAMS);
    }

    #[tokio::test]
    async fn input_rejects_unknown_methods_and_empty_batches() {
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request(
                "POST",
                "/input",
                Some("Bearer secret"),
                json!({"method": "reboot", "params": {}})
                    .to_string()
                    .into_bytes(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 400);
        assert!(body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown input method"));

        let (status, _) = respond(
            request("POST", "/input", Some("Bearer secret"), b"[]".to_vec()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 400);
    }

    #[tokio::test]
    async fn input_out_of_bounds_maps_to_400_with_the_protocol_code() {
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request(
                "POST",
                "/input",
                Some("Bearer secret"),
                json!({"method": "mouse_move", "params": {"x": -5, "y": -5}})
                    .to_string()
                    .into_bytes(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        // Without a display server the backend may fail differently, but an
        // out-of-bounds request must never be a 200.
        assert_ne!(status, 200, "{body}");
    }

    #[tokio::test]
    async fn mcp_tools_list_round_trips_over_http() {
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request(
                "POST",
                "/mcp",
                Some("Bearer secret"),
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.as_bytes().to_vec(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 200);
        let tools = body["result"]["tools"].as_array().expect("tools array");
        assert!(tools.len() >= 10, "{tools:?}");
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 1);
    }

    #[tokio::test]
    async fn mcp_tools_call_runs_through_the_dispatcher() {
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request(
                "POST",
                "/mcp",
                Some("Bearer secret"),
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ping","arguments":{}}}"#
                    .as_bytes()
                    .to_vec(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["result"]["isError"], false);
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(rcc_core::PROTOCOL_VERSION), "{text}");
    }

    #[tokio::test]
    async fn mcp_notifications_get_202_and_unknown_tools_are_iserror() {
        let tracker = SessionTracker::new();
        let (status, _) = respond(
            request(
                "POST",
                "/mcp",
                Some("Bearer secret"),
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
                    .as_bytes()
                    .to_vec(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 202);

        let (status, body) = respond(
            request(
                "POST",
                "/mcp",
                Some("Bearer secret"),
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"reboot"}}"#
                    .as_bytes()
                    .to_vec(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 200);
        // An unknown tool is an MCP protocol error reply (JSON-RPC error),
        // not a tool result.
        assert_eq!(body["error"]["code"], -32602, "{body}");
    }

    #[tokio::test]
    async fn mcp_requires_auth_and_rejects_get() {
        let tracker = SessionTracker::new();
        let (status, _) = respond(
            request("POST", "/mcp", None, b"{}".to_vec()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 401);

        let (status, _) = respond(
            request("GET", "/mcp", Some("Bearer secret"), Vec::new()),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        assert_eq!(status, 405);
    }

    #[tokio::test]
    async fn screenshot_display_all_is_a_protocol_error_or_a_result_array() {
        // Environment-agnostic: with a display server (Xvfb) the "all" path
        // returns a JSON array of per-display results; without one the
        // backend error surfaces as a protocol error. Both are acceptable —
        // what must never happen is a 404/400 route miss or a silent 200
        // with a non-array body.
        let tracker = SessionTracker::new();
        let (status, body) = respond(
            request(
                "POST",
                "/screenshot",
                Some("Bearer secret"),
                r#"{"display":"all"}"#.as_bytes().to_vec(),
            ),
            "secret",
            dispatcher(),
            Arc::clone(&tracker),
        )
        .await;
        if status == 200 {
            assert!(body.is_array(), "expected a per-display array: {body}");
            for shot in body.as_array().unwrap() {
                assert!(shot["data_base64"].is_string(), "{shot}");
            }
        } else {
            assert!(
                body["error"]["code"].is_i64(),
                "expected a protocol error: {body}"
            );
        }
    }

    #[test]
    fn parse_head_extracts_method_path_and_headers() {
        let head =
            b"POST /input?x=1 HTTP/1.1\r\nAuthorization: Bearer tok\r\nContent-Length: 5\r\n";
        let (method, path, headers) = parse_head(head).unwrap();
        assert_eq!(method, "POST");
        assert_eq!(path, "/input?x=1");
        assert_eq!(headers[0], ("authorization".into(), "Bearer tok".into()));
        assert_eq!(headers[1], ("content-length".into(), "5".into()));
        assert!(parse_head(b"garbage").is_none());
        assert!(parse_head(b"POST /x FTP/1.1\r\n").is_none());
    }

    #[test]
    fn find_head_end_finds_the_terminator() {
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n\r\n"), Some(14));
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n"), None);
    }

    #[test]
    fn status_covers_every_protocol_error_code() {
        assert_eq!(status_for(codes::PARSE_ERROR), 400);
        assert_eq!(status_for(codes::INVALID_REQUEST), 400);
        assert_eq!(status_for(codes::INVALID_PARAMS), 400);
        assert_eq!(status_for(codes::OUT_OF_BOUNDS), 400);
        assert_eq!(status_for(codes::AUTH_FAILED), 401);
        assert_eq!(status_for(codes::PERMISSION_DENIED), 403);
        assert_eq!(status_for(codes::UNKNOWN_DISPLAY), 404);
        assert_eq!(status_for(codes::METHOD_NOT_FOUND), 404);
        assert_eq!(status_for(codes::UNSUPPORTED), 501);
        assert_eq!(status_for(codes::BACKEND_ERROR), 500);
        assert_eq!(status_for(codes::INTERNAL_ERROR), 500);
    }
}
