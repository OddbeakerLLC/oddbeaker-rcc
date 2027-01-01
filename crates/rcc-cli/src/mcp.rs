//! Minimal MCP (Model Context Protocol) server over stdio: exposes the RCC
//! operations as MCP tools so MCP-capable agent frameworks can drive an
//! rcc-agent with zero client code (operator request, 2026-12-31).
//!
//! Transport: newline-delimited JSON-RPC 2.0 on stdin/stdout (the MCP stdio
//! transport). The process connects to the agent as a normal RCC client
//! (TLS + TOFU pin + pairing token — the same path `rcc-cli` uses) and
//! translates `tools/call` into REST calls. Everything that is not an MCP
//! frame goes to stderr; stdout carries protocol frames only.
//!
//! The protocol core (tool table, message handling, result shaping) lives in
//! `rcc_core::mcp` and is shared with the agent's MCP-over-HTTP endpoint
//! (`POST /mcp`) so both surfaces behave identically.

pub use rcc_core::mcp::{handle_message, tool_result, Action, SUPPORTED_PROTOCOL_VERSIONS};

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
    fn stdio_bridge_reexports_the_shared_core() {
        // The stdio bridge and POST /mcp must speak the same protocol: the
        // tool table and message handling come from one place.
        let action = handle_message(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
        let Action::Reply(v) = action else {
            panic!("expected reply");
        };
        assert!(v["result"]["tools"].as_array().unwrap().len() >= 10);
        assert_eq!(
            SUPPORTED_PROTOCOL_VERSIONS.last().copied().unwrap(),
            "2025-06-18"
        );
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
