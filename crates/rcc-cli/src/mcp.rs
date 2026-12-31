//! Minimal MCP (Model Context Protocol) server over stdio: exposes the RCC
//! operations as MCP tools so MCP-capable agent frameworks can drive an
//! rcc-agent with zero client code (operator request, 2026-12-31).
//!
//! Transport: newline-delimited JSON-RPC 2.0 on stdin/stdout (the MCP stdio
//! transport). The process connects to the agent as a normal RCC client
//! (TLS + TOFU pin + pairing token — the same path `rcc-cli` uses) and
//! translates `tools/call` into JSON-RPC method calls. Everything that is
//! not an MCP frame goes to stderr; stdout carries protocol frames only.
//!
//! Supported: `initialize`, `notifications/initialized`, `ping`,
//! `tools/list`, `tools/call`. Tool errors are reported as tool results with
//! `isError: true` (MCP convention); protocol violations get JSON-RPC errors.

use rcc_core::methods;

/// One MCP tool: name + description + JSON-Schema input schema.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: serde_json::Value,
}

/// MCP protocol versions this server can speak (newest last).
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];

/// The tool table: one tool per RCC protocol method, schemas mirroring the
/// JSON-RPC params (protocol/PROTOCOL.md).
pub fn tools() -> Vec<Tool> {
    let obj = |props: serde_json::Map<String, serde_json::Value>, required: &[&str]| {
        let mut schema = serde_json::json!({ "type": "object", "properties": props });
        if !required.is_empty() {
            schema["required"] =
                serde_json::json!(required.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        }
        schema
    };
    let display = || serde_json::json!({ "type": "integer", "description": "Display id (omit for the primary display)" });
    let point = |desc: &str| {
        serde_json::json!({
            "type": "object",
            "description": desc,
            "properties": {
                "x": { "type": "integer" },
                "y": { "type": "integer" }
            },
            "required": ["x", "y"]
        })
    };
    vec![
        Tool {
            name: "ping",
            description: "Check the agent is alive; returns its protocol version.",
            schema: obj(serde_json::Map::new(), &[]),
        },
        Tool {
            name: "list_displays",
            description: "List displays with id, bounds and scale factor.",
            schema: obj(serde_json::Map::new(), &[]),
        },
        Tool {
            name: "screenshot",
            description:
                "Capture a screenshot as a JPEG image (base64 in the result).",
            schema: obj(
                [
                    (
                        "display".to_string(),
                        serde_json::json!({ "type": "integer", "description": "Display id (omit for the primary display)" }),
                    ),
                    (
                        "region".to_string(),
                        point("Sub-rectangle in display-local pixels: {\"x\",\"y\",\"width\",\"height\"}"),
                    ),
                    (
                        "quality".to_string(),
                        serde_json::json!({ "type": "integer", "minimum": 1, "maximum": 100, "description": "JPEG quality (default 80)" }),
                    ),
                ]
                .into_iter()
                .collect(),
                &[],
            ),
        },
        Tool {
            name: "mouse_move",
            description: "Move the mouse cursor to absolute screen coordinates.",
            schema: obj(
                [
                    ("display".to_string(), display()),
                    ("x".to_string(), serde_json::json!({ "type": "integer", "description": "Absolute screen X pixel" })),
                    ("y".to_string(), serde_json::json!({ "type": "integer", "description": "Absolute screen Y pixel" })),
                ]
                .into_iter()
                .collect(),
                &["x", "y"],
            ),
        },
        Tool {
            name: "mouse_click",
            description: "Press/release a mouse button at the current or given position.",
            schema: obj(
                [
                    ("display".to_string(), display()),
                    ("x".to_string(), serde_json::json!({ "type": "integer" })),
                    ("y".to_string(), serde_json::json!({ "type": "integer" })),
                    (
                        "button".to_string(),
                        serde_json::json!({ "type": "string", "enum": ["left", "middle", "right"], "description": "Default left" }),
                    ),
                    (
                        "count".to_string(),
                        serde_json::json!({ "type": "integer", "description": "Click count, 1 = single, 2 = double (default 1)" }),
                    ),
                ]
                .into_iter()
                .collect(),
                &[],
            ),
        },
        Tool {
            name: "mouse_double_click",
            description: "Double-click (left button) at the current or given position.",
            schema: obj(
                [
                    ("display".to_string(), display()),
                    ("x".to_string(), serde_json::json!({ "type": "integer" })),
                    ("y".to_string(), serde_json::json!({ "type": "integer" })),
                ]
                .into_iter()
                .collect(),
                &[],
            ),
        },
        Tool {
            name: "mouse_drag",
            description: "Press-hold-move-release drag between two points.",
            schema: obj(
                [
                    ("display".to_string(), display()),
                    ("from".to_string(), point("Drag start point")),
                    ("to".to_string(), point("Drag end point")),
                    (
                        "button".to_string(),
                        serde_json::json!({ "type": "string", "enum": ["left", "middle", "right"], "description": "Default left" }),
                    ),
                ]
                .into_iter()
                .collect(),
                &["from", "to"],
            ),
        },
        Tool {
            name: "scroll",
            description: "Scroll by a number of clicks in a direction.",
            schema: obj(
                [
                    ("display".to_string(), display()),
                    ("x".to_string(), serde_json::json!({ "type": "integer" })),
                    ("y".to_string(), serde_json::json!({ "type": "integer" })),
                    (
                        "delta".to_string(),
                        serde_json::json!({ "type": "integer", "minimum": 1, "description": "Number of scroll clicks" }),
                    ),
                    (
                        "direction".to_string(),
                        serde_json::json!({ "type": "string", "enum": ["up", "down", "left", "right"] }),
                    ),
                ]
                .into_iter()
                .collect(),
                &["delta", "direction"],
            ),
        },
        Tool {
            name: "key",
            description:
                "Send a key event (X keysym name or single character) with optional modifiers.",
            schema: obj(
                [
                    (
                        "key".to_string(),
                        serde_json::json!({ "type": "string", "description": "Key name (Return, space, F1, …) or a single character" }),
                    ),
                    (
                        "modifiers".to_string(),
                        serde_json::json!({ "type": "array", "items": { "type": "string", "enum": ["ctrl", "alt", "shift", "super"] } }),
                    ),
                    (
                        "direction".to_string(),
                        serde_json::json!({ "type": "string", "enum": ["tap", "press", "release"], "description": "Default tap (press + release)" }),
                    ),
                ]
                .into_iter()
                .collect(),
                &["key"],
            ),
        },
        Tool {
            name: "type_text",
            description: "Type a unicode string as if typed on the keyboard.",
            schema: obj(
                [(
                    "text".to_string(),
                    serde_json::json!({ "type": "string", "description": "The text to type" }),
                )]
                .into_iter()
                .collect(),
                &["text"],
            ),
        },
    ]
}

/// What to do with one incoming MCP message.
#[derive(Debug)]
pub enum Action {
    /// Send this JSON value as a response on stdout.
    Reply(serde_json::Value),
    /// Execute this RCC method against the agent, then answer the request id.
    Tool {
        id: serde_json::Value,
        method: String,
        params: Option<serde_json::Value>,
    },
    /// Nothing to send (notification or unparseable garbage).
    Nothing,
}

/// Handle one newline-delimited MCP message (pure; the caller executes
/// [`Action::Tool`] against the live connection).
pub fn handle_message(line: &str) -> Action {
    let msg: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Action::Nothing,
    };
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let id = msg.get("id").cloned();
    let is_request = id.is_some() && !matches!(id, Some(serde_json::Value::Null));
    let params = msg.get("params").cloned();

    match (method, is_request) {
        ("initialize", true) => {
            let requested = params
                .as_ref()
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested.to_string()
            } else {
                SUPPORTED_PROTOCOL_VERSIONS[0].to_string()
            };
            Action::Reply(serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "rcc-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
        }
        ("ping", true) => Action::Reply(ok(id, serde_json::json!({}))),
        ("tools/list", true) => {
            let tools: Vec<serde_json::Value> = tools()
                .into_iter()
                .map(|t| {
                    serde_json::json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": t.schema,
                    })
                })
                .collect();
            Action::Reply(ok(id, serde_json::json!({ "tools": tools })))
        }
        ("tools/call", true) => {
            let name = params
                .as_ref()
                .and_then(|p| p.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let arguments = params
                .as_ref()
                .and_then(|p| p.get("arguments"))
                .cloned()
                .filter(|v| !v.is_null())
                // No arguments = default params (e.g. a full-display
                // screenshot); an empty object parses cleanly everywhere.
                .unwrap_or_else(|| serde_json::json!({}));
            let method = match tool_method(&name) {
                Some(m) => m,
                None => return Action::Reply(error(id, -32602, &format!("unknown tool {name:?}"))),
            };
            Action::Tool {
                id: id.unwrap_or(serde_json::Value::Null),
                method,
                params: Some(arguments),
            }
        }
        // Notifications (no id): acknowledge nothing, just consume them.
        (_, false) => Action::Nothing,
        // Unknown request method.
        (_, true) => Action::Reply(error(id, -32601, &format!("method not found: {method}"))),
    }
}

/// Map an MCP tool name to its RCC JSON-RPC method.
fn tool_method(name: &str) -> Option<String> {
    let m = match name {
        "ping" => methods::PING,
        "list_displays" => methods::LIST_DISPLAYS,
        "screenshot" => methods::SCREENSHOT,
        "mouse_move" => methods::MOUSE_MOVE,
        "mouse_click" => methods::MOUSE_CLICK,
        "mouse_double_click" => methods::MOUSE_DOUBLE_CLICK,
        "mouse_drag" => methods::MOUSE_DRAG,
        "scroll" => methods::SCROLL,
        "key" => methods::KEY,
        "type_text" => methods::TYPE_TEXT,
        _ => return None,
    };
    Some(m.to_string())
}

/// Build the MCP `tools/call` response from a tool outcome. Successes become
/// text content (pretty JSON); screenshots become an image content block so
/// vision-capable clients see the frame directly; failures become a result
/// with `isError: true` (MCP convention — tool failures are not protocol
/// errors).
pub fn tool_result(
    id: serde_json::Value,
    method: &str,
    outcome: Result<serde_json::Value, (i32, String)>,
) -> serde_json::Value {
    match outcome {
        Ok(value) => {
            let content = if method == methods::SCREENSHOT {
                let data = value
                    .get("data_base64")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let meta = format!(
                    "screenshot display {} {}x{} (scale {})",
                    value.get("display").and_then(|v| v.as_i64()).unwrap_or(0),
                    value.get("width").and_then(|v| v.as_u64()).unwrap_or(0),
                    value.get("height").and_then(|v| v.as_u64()).unwrap_or(0),
                    value
                        .get("scale_factor")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1.0),
                );
                serde_json::json!([
                    { "type": "image", "mimeType": "image/jpeg", "data": data },
                    { "type": "text", "text": meta }
                ])
            } else {
                serde_json::json!([{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string()),
                }])
            };
            ok(
                Some(id),
                serde_json::json!({ "content": content, "isError": false }),
            )
        }
        Err((code, message)) => ok(
            Some(id),
            serde_json::json!({
                "content": [{ "type": "text", "text": format!("agent error {code}: {message}") }],
                "isError": true
            }),
        ),
    }
}

fn ok(id: Option<serde_json::Value>, result: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "jsonrpc": "2.0", "id": id.unwrap_or(serde_json::Value::Null), "result": result })
}

fn error(id: Option<serde_json::Value>, code: i64, message: &str) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(serde_json::Value::Null),
        "error": { "code": code, "message": message }
    })
}

/// Run the stdio loop: read newline-delimited MCP messages from stdin,
/// execute tool calls against `conn`, write responses to stdout. Returns on
/// EOF (clean shutdown) or when the agent connection fails.
pub async fn run_stdio(conn: &mut rcc_transport::client::Connection) -> Result<(), String> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = std::io::stdout();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("read stdin: {e}"))?;
        if n == 0 {
            return Ok(()); // client closed the pipe: clean shutdown
        }
        match handle_message(line.trim()) {
            Action::Nothing => {}
            Action::Reply(value) => emit(&mut stdout, &value)?,
            Action::Tool { id, method, params } => {
                let outcome = match conn.call(&method, params).await {
                    Ok(resp) => match resp.error {
                        Some(err) => Err((err.code, err.message)),
                        None => Ok(resp.result.unwrap_or(serde_json::json!({}))),
                    },
                    Err(e) => {
                        let _ = emit(
                            &mut stdout,
                            &tool_result(id, &method, Err((-32603, e.to_string()))),
                        );
                        return Err(format!("agent connection failed: {e}"));
                    }
                };
                emit(&mut stdout, &tool_result(id, &method, outcome))?;
            }
        }
    }
}

/// Write one MCP frame to stdout (the only thing ever written there).
fn emit(stdout: &mut std::io::Stdout, value: &serde_json::Value) -> Result<(), String> {
    use std::io::Write;
    let mut text = serde_json::to_string(value).map_err(|e| format!("serialize: {e}"))?;
    text.push('\n');
    stdout
        .write_all(text.as_bytes())
        .map_err(|e| format!("write stdout: {e}"))?;
    stdout.flush().map_err(|e| format!("flush stdout: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn initialize_negotiates_a_supported_version() {
        let action = handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"c","version":"1"}}}"#,
        );
        let Action::Reply(v) = action else {
            panic!("expected reply");
        };
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(v["result"]["serverInfo"]["name"], "rcc-mcp");
        assert!(v["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn initialize_falls_back_to_the_oldest_supported_version() {
        let action = handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
        );
        let Action::Reply(v) = action else {
            panic!("expected reply");
        };
        assert_eq!(v["result"]["protocolVersion"], "2024-11-05");
    }

    #[test]
    fn notifications_produce_no_output() {
        assert!(matches!(
            handle_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            Action::Nothing
        ));
        assert!(matches!(handle_message("not json"), Action::Nothing));
    }

    #[test]
    fn tools_list_exposes_every_operation_with_schemas() {
        let action = handle_message(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        let Action::Reply(v) = action else {
            panic!("expected reply");
        };
        let tools = v["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in [
            "ping",
            "list_displays",
            "screenshot",
            "mouse_move",
            "mouse_click",
            "mouse_double_click",
            "mouse_drag",
            "scroll",
            "key",
            "type_text",
        ] {
            assert!(
                names.contains(&expected),
                "missing tool {expected}: {names:?}"
            );
        }
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        }
        // Required fields mirror the protocol params.
        let mouse_move = tools.iter().find(|t| t["name"] == "mouse_move").unwrap();
        assert_eq!(mouse_move["inputSchema"]["required"], json!(["x", "y"]));
        let key = tools.iter().find(|t| t["name"] == "key").unwrap();
        assert_eq!(key["inputSchema"]["required"], json!(["key"]));
    }

    #[test]
    fn tools_call_maps_to_the_rcc_method() {
        let action = handle_message(
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"type_text","arguments":{"text":"hello"}}}"#,
        );
        match action {
            Action::Tool { id, method, params } => {
                assert_eq!(id, json!(7));
                assert_eq!(method, "type_text");
                assert_eq!(params, Some(json!({"text": "hello"})));
            }
            other => panic!("expected tool call, got {other:?}"),
        }
    }

    #[test]
    fn unknown_tool_is_an_invalid_params_error() {
        let action = handle_message(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"reboot"}}"#,
        );
        let Action::Reply(v) = action else {
            panic!("expected reply");
        };
        assert_eq!(v["error"]["code"], -32602);
    }

    #[test]
    fn unknown_request_method_is_method_not_found() {
        let action = handle_message(r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#);
        let Action::Reply(v) = action else {
            panic!("expected reply");
        };
        assert_eq!(v["error"]["code"], -32601);
    }

    #[test]
    fn tool_result_wraps_success_as_text_content() {
        let v = tool_result(json!(1), "mouse_move", Ok(json!({})));
        assert_eq!(v["result"]["isError"], false);
        assert_eq!(v["result"]["content"][0]["type"], "text");
    }

    #[test]
    fn tool_result_screenshot_becomes_an_image_content_block() {
        let shot = json!({
            "display": 0, "format": "jpeg", "width": 1366, "height": 768,
            "scale_factor": 1.0, "data_base64": "QUJD"
        });
        let v = tool_result(json!(2), "screenshot", Ok(shot));
        let content = &v["result"]["content"];
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["mimeType"], "image/jpeg");
        assert_eq!(content[0]["data"], "QUJD");
        assert!(content[1]["text"].as_str().unwrap().contains("1366x768"));
    }

    #[test]
    fn tool_result_failure_is_iserror_true_not_a_protocol_error() {
        let v = tool_result(
            json!(3),
            "mouse_move",
            Err((-32002, "out of bounds".into())),
        );
        assert_eq!(v["result"]["isError"], true);
        assert!(v["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("-32002"));
        assert!(v.get("error").is_none());
    }
}
