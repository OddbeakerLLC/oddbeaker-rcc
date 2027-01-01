# RCC Protocol (client ↔ agent) — v1.1 (REST)

Status: **MVP canonical reference** (operator-approved MVP spec, `docs/MVP-SPEC.md`; decisions 2027-01-01). The MVP speaks **one** network protocol: plain HTTPS REST with per-request Bearer-token auth. The pre-MVP WebSocket JSON-RPC transport was removed entirely (operator decision: delete, not dormancy); this doc describes the live surface. JSON-RPC 2.0 lives on in the error-code vocabulary and in the MCP surfaces.

## Principles

- **Agent-agnostic.** Any client drives an RCC agent with the same protocol: BizAgent, Hermes, OpenClaw, or a plain script. Nothing needs to be installed on the connecting machine.
- **REST over HTTPS.** Four endpoints, one request per connection (`Connection: close`), JSON bodies. No sessions, no streaming, no push, no state.
- **Stateless auth.** The pairing token rides on **every** request as `Authorization: Bearer <token>`; `GET /ping` is the explicit "am I paired?" verification step. There is no login/session-key exchange (operator decision: stateless per-request auth).

## Transport & security

- TLS 1.2+ with the agent's self-signed certificate (generated on first run, stored `0600`). Clients pin the certificate's SHA-256 fingerprint (TOFU) and refuse to send the token on mismatch — see `docs/SECURITY.md`.
- Default bind: loopback `127.0.0.1:9381` (Local mode); the tray app's Remote mode binds `0.0.0.0:9381` with a persistent warning in the UI.
- Wrong or missing token → HTTP **401** with `{"error":{"code":-32000,"message":"…"}}` before any processing (constant-time comparison). There is no unauthenticated endpoint.

## Endpoints (the complete surface)

| # | Endpoint | Body | Result |
|---|---|---|---|
| 1 | `GET /ping` | — | `{ "version": "1.0", "agent": "rcc-agent" }` |
| 2 | `POST /input` | one operation `{"method":"<op>","params":{…}}` or a JSON **array** of those (run in order, stop at first error) | the op's result (`{}` for input ops), or `{"results":[…]}` for a batch |
| 3 | `GET /displays` | — | array of `{ id, x, y, width, height, scale_factor }` |
| 4 | `POST /screenshot` | `{"display"?, "region"? {x,y,width,height}, "quality"?}` (empty body = full primary display) | `{ display, format:"jpeg", width, height, scale_factor, data_base64 }` — `data_base64` holds the JPEG bytes |
| 5 | `POST /mcp` | one MCP JSON-RPC message | its MCP response (see §MCP) |

`POST /screenshot` with `{"display":"all"}` returns a JSON **array** with one screenshot result per display (the one API addition in the MVP).

Wrong HTTP method for a path → **405**; unknown path → **404**; malformed JSON body → **400**.

### Input operations (`POST /input`)

All mouse/keyboard, nothing else. Coordinates are absolute pixels in the display's space (points on macOS); `display` omitted → primary display; optional position omitted → current cursor position.

| Method | Params |
|---|---|
| `mouse_move` | `{ display?, x, y }` |
| `mouse_click` | `{ display?, x?, y?, button? ("left"\|"middle"\|"right", default left), count? }` |
| `mouse_double_click` | `{ display?, x?, y? }` |
| `mouse_drag` | `{ display?, from: {x,y}, to: {x,y}, button? }` |
| `scroll` | `{ display?, x?, y?, delta, direction ("up"\|"down"\|"left"\|"right") }` |
| `key` | `{ key, modifiers? (subset of ctrl/alt/shift/super), direction? ("tap"\|"press"\|"release", default tap) }` |
| `type_text` | `{ text }` |

`key` accepts an X-style keysym name (`Return`, `F1`, `space`, …) or a single character; `type_text` types any string the platform can encode (X11: server keymap with Unicode keysyms; Windows: `KEYEVENTF_UNICODE`). `screenshot` defaults: `format` `jpeg`, `quality` 80, full display; `webp` is reserved (returns `UNSUPPORTED`). With a `display` given, points must lie inside that display (`OUT_OF_BOUNDS` otherwise); without one, inside the whole screen (Windows: the virtual desktop).

## Errors

Standard JSON-RPC 2.0 codes plus RCC protocol-specific codes, preserved in the HTTP body. **Final for the MVP:**

| Code | Name | HTTP | Meaning |
|---|---|---|---|
| -32700 | parse error | 400 | Body was not valid JSON |
| -32600 | invalid request | 400/405 | Not a valid request / wrong method for the path |
| -32601 | method not found | 404 | Unknown path (or unknown MCP method) |
| -32602 | invalid params | 400 | Params failed schema/type validation |
| -32603 | internal error | 500 | Unexpected agent-side failure |
| -32000 | auth failed | 401 | Token missing/invalid |
| -32001 | unknown display | 404 | Requested display id does not exist |
| -32002 | out of bounds | 400 | Coordinates/region fall outside the target display |
| -32003 | backend error | 500 | Screen capture or input injection backend failure |
| -32004 | permission denied | 403 | OS permission missing (e.g. macOS Screen Recording) |
| -32005 | unsupported | 501 | Method/capability not implemented on this platform |

Error `data`, when present, is a JSON object with human-readable detail.

## Audit & consent (not part of the wire)

Every authenticated input/screenshot call is appended to the local audit log (`<data-dir>/audit.log`, `0600`) before the response returns — UTC timestamp, method, coarse params, outcome; `type_text` content is never logged (length only). Each REST request counts as a consent-indicator session for its duration: the on-screen red banner (per screen) and the red tray icon are shown while an agent is actively controlling the machine, exactly as for any other client.

## MCP (two surfaces, one tool table)

- **MCP-over-HTTP (served by the agent, MVP decision 2027-01-01):** `POST /mcp` accepts one MCP JSON-RPC message (`initialize`, `tools/list`, `tools/call`, `ping`; notifications → `202`) with the same Bearer token, and answers with the MCP response as a JSON body. `tools/call` runs through the same dispatcher as the REST endpoints (same audit log, same consent tracking); `screenshot` returns an MCP image content block (`image/jpeg`, base64); tool failures are results with `isError: true`. SSE streaming is out of MVP scope (`GET /mcp` → 405).
- **MCP-over-stdio (controller side):** `rcc-cli mcp` runs the same tool table over the MCP stdio transport for frameworks that prefer a subprocess; it connects to the agent as a normal REST client (`--url`/`--token-file`/`--profile`, TOFU pin).

Both surfaces share one implementation (`rcc_core::mcp`) — the adapter is a thin layer over the same operations, never a second control protocol.

## Zero-install clients

No client program is required on the connecting machine: the protocol is plain TLS + HTTP + JSON and is implementable with a standard library alone (manual SHA-256 fingerprint pin instead of CA verification, `Authorization: Bearer <token>` on every request). See `docs/ZERO-INSTALL.md` for the information package and security posture, and `protocol/zero-install-client.py` for a complete Python 3 stdlib reference client. `rcc-cli` is an optional convenience, never a requirement.

## Versioning

`GET /ping` returns the agent's protocol version (`"1.0"` for this surface). Additive changes (new endpoints, new optional params) bump the minor version; breaking changes bump major and are avoided within v1.
