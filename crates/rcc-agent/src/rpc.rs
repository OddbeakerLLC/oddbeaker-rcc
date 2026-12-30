//! JSON-RPC dispatch: maps protocol methods onto the platform backend.

use rcc_core::{codes, methods, PingResult, Request, Response, ScreenshotParams, PROTOCOL_VERSION};

use crate::backend;

/// Handle one decoded JSON-RPC request. Runs blocking backend work off the
/// async runtime via `spawn_blocking`.
pub async fn dispatch(req: Request) -> Response {
    match req.method.as_str() {
        methods::PING => Response::ok(
            req.id,
            serde_json::to_value(PingResult {
                version: PROTOCOL_VERSION.to_string(),
                agent: "rcc-agent".to_string(),
            })
            .unwrap(),
        ),
        methods::LIST_DISPLAYS => {
            let id = req.id;
            run_blocking(id, move || {
                let b = backend::backend();
                serde_json::to_value(b.list_displays()?).map_err(Into::into)
            })
            .await
        }
        methods::SCREENSHOT => {
            let id = req.id;
            run_blocking(id, move || {
                let params: ScreenshotParams = req.params_as()?;
                let b = backend::backend();
                serde_json::to_value(b.screenshot(&params)?).map_err(Into::into)
            })
            .await
        }
        // Input methods are protocol v1 but land in M2.
        methods::MOUSE_MOVE
        | methods::MOUSE_CLICK
        | methods::MOUSE_DOUBLE_CLICK
        | methods::MOUSE_DRAG
        | methods::SCROLL
        | methods::KEY
        | methods::TYPE_TEXT => Response::err(
            req.id,
            codes::UNSUPPORTED,
            "input injection lands in M2; this agent build is observe-only",
        ),
        other => Response::err(
            req.id,
            codes::METHOD_NOT_FOUND,
            &format!("unknown method {other:?}"),
        ),
    }
}

/// Run a blocking backend call off the async runtime, mapping errors to RPC errors.
async fn run_blocking<F>(id: i64, f: F) -> Response
where
    F: FnOnce() -> Result<serde_json::Value, rcc_core::RpcError> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(value)) => Response::ok(id, value),
        Ok(Err(err)) => Response::from_error(id, err),
        Err(join_err) => Response::err(id, codes::INTERNAL_ERROR, &format!("worker: {join_err}")),
    }
}
