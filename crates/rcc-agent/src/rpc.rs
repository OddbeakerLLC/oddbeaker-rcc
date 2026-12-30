//! JSON-RPC dispatch: maps protocol methods onto the platform backend.

use rcc_core::{
    codes, methods, KeyParams, MouseClickParams, MouseDoubleClickParams, MouseDragParams,
    MouseMoveParams, PingResult, Request, Response, ScreenshotParams, ScrollParams, TypeTextParams,
    PROTOCOL_VERSION,
};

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
        // Input methods (M2): mouse + keyboard injection via the platform backend.
        methods::MOUSE_MOVE => {
            let id = req.id;
            run_blocking(id, move || {
                let params: MouseMoveParams = req.params_as()?;
                backend::backend().mouse_move(&params)?;
                Ok(serde_json::json!({}))
            })
            .await
        }
        methods::MOUSE_CLICK => {
            let id = req.id;
            run_blocking(id, move || {
                let params: MouseClickParams = req.params_as()?;
                backend::backend().mouse_click(&params)?;
                Ok(serde_json::json!({}))
            })
            .await
        }
        methods::MOUSE_DOUBLE_CLICK => {
            let id = req.id;
            run_blocking(id, move || {
                let params: MouseDoubleClickParams = req.params_as()?;
                backend::backend().mouse_double_click(&params)?;
                Ok(serde_json::json!({}))
            })
            .await
        }
        methods::MOUSE_DRAG => {
            let id = req.id;
            run_blocking(id, move || {
                let params: MouseDragParams = req.params_as()?;
                backend::backend().mouse_drag(&params)?;
                Ok(serde_json::json!({}))
            })
            .await
        }
        methods::SCROLL => {
            let id = req.id;
            run_blocking(id, move || {
                let params: ScrollParams = req.params_as()?;
                backend::backend().scroll(&params)?;
                Ok(serde_json::json!({}))
            })
            .await
        }
        methods::KEY => {
            let id = req.id;
            run_blocking(id, move || {
                let params: KeyParams = req.params_as()?;
                backend::backend().key(&params)?;
                Ok(serde_json::json!({}))
            })
            .await
        }
        methods::TYPE_TEXT => {
            let id = req.id;
            run_blocking(id, move || {
                let params: TypeTextParams = req.params_as()?;
                backend::backend().type_text(&params)?;
                Ok(serde_json::json!({}))
            })
            .await
        }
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
