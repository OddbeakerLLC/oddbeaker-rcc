# RCC Protocol (client ↔ agent) — v1.0

Status: M1 canonical reference. Wire framing, error codes and auth are **final for v1**; method names and semantics are stable from this doc.

## Principles

- **Agent-agnostic.** Any client drives an RCC agent with the same protocol: BizAgent via a future MCP server, Hermes, OpenClaw, or a plain script. Non-MCP clients are first-class; the MCP layer is a thin adapter over this protocol, never a separate surface.
- **JSON-RPC 2.0.** Requests, responses, and errors follow JSON-RPC 2.0. Server-initiated events (e.g. `screen_changed` notifications) use JSON-RPC notifications; push/streaming is a v2 candidate — v1 is pull-only.
- **Remote-first.** The primary transport is network WebSocket over TLS with token authentication, designed in from the start. Localhost UDS/stdio exist as conveniences and use the exact same message stream.

## Transports

| Transport | Use | Security |
|---|---|---|
| `wss://` WebSocket over TLS | **Primary** — client on a different machine from the agent | TLS 1.2+; pairing token presented at handshake; self-signed cert pinned on first connect (see `docs/SECURITY.md`) |
| Unix domain socket / stdio | Convenience for same-machine clients (planned) | Same token check (defense in depth); no TLS needed on-loopback |

### Wire framing (final for v1)

- **One JSON-RPC message per WebSocket text frame.** Each frame carries exactly one complete JSON document (request or response); no batching, no fragmentation across frames.
- Request `id` is a JSON **integer** in v1; the agent echoes it verbatim in the response.
- `params` is a JSON object or absent; `result` is a JSON object.
- Binary frames are not part of the protocol and are ignored by the agent.
- The agent sends no server-initiated frames in v1 (no notifications yet).
- Clients SHOULD send a WebSocket close frame when done; agents tolerate abrupt disconnects.

## Authentication

- On first run the agent generates a **pairing token** (32 random bytes, base64url — 43 chars) and stores it locally with `0600` permissions (never in the repo).
- A client authenticates at connection setup by presenting the token as an `Authorization: Bearer <token>` header on the WebSocket upgrade request. (UDS/stdio, when they land, will use an `auth` message before any RPC.)
- The token check is constant-time and happens **inside the upgrade handshake**: no token, wrong token → HTTP 401 and the socket is closed before any RPC is processed.
- `rcc-agent --print-token` prints the token once for copying to a client.

## Methods (v1)

All coordinate-bearing methods use **absolute screen coordinates** scoped to a display id, matching how humans and agents reason about the screen.

| Method | Params (summary) | Result (summary) |
|---|---|---|
| `ping` | — | `{ "version": "1.0", "agent": "rcc-agent" }` |
| `list_displays` | — | array of `{ id, x, y, width, height, scale_factor }` |
| `screenshot` | `{ display?, region? {x,y,width,height}, format? ("jpeg"\|"webp"), quality? 1..=100 }` | `{ display, format, width, height, scale_factor, data_base64 }` |
| `mouse_move` | `{ display, x, y }` | `{}` |
| `mouse_click` | `{ display?, x?, y?, button ("left"\|"right"\|"middle"), count? }` | `{}` |
| `mouse_double_click` | `{ display?, x?, y? }` | `{}` |
| `mouse_drag` | `{ display, from: {x,y}, to: {x,y}, button? }` | `{}` |
| `scroll` | `{ display?, x?, y?, delta, direction ("up"\|"down"\|"left"\|"right") }` | `{}` |
| `key` | `{ key, modifiers? (subset of ctrl/alt/shift/super), direction? ("press"\|"release"\|"tap") }` | `{}` |
| `type_text` | `{ text }` | `{}` |

`display` omitted → primary display. Optional position omitted → current cursor position. `screenshot` defaults: `format` `jpeg`, `quality` 80, full display. `webp` is reserved (returns `UNSUPPORTED` until implemented). Input methods (`mouse_*`, `scroll`, `key`, `type_text`) are protocol v1: implemented on Linux/X11 (XTest) since M2 and on Windows (SendInput) since M3; platforms without an input backend yet return `UNSUPPORTED`. Coordinates are absolute screen coordinates; with a `display` given the point must lie inside that display (`OUT_OF_BOUNDS` otherwise), without one inside the whole screen (on Windows: the virtual desktop spanning all monitors). `key` accepts an X-style keysym name (`Return`, `F1`, `space`, …) or a single character; `type_text` types any string the platform can encode (X11: via the server keymap with Unicode keysyms; Windows: via `KEYEVENTF_UNICODE`, so any BMP/astral text works).

## Errors

Standard JSON-RPC 2.0 codes plus RCC protocol-specific codes in the server-error range. **Final for v1:**

| Code | Name | Meaning |
|---|---|---|
| -32700 | parse error | Frame was not valid JSON |
| -32600 | invalid request | Not a valid JSON-RPC 2.0 request |
| -32601 | method not found | Unknown method name |
| -32602 | invalid params | Params failed schema/type validation |
| -32603 | internal error | Unexpected agent-side failure |
| -32000 | auth failed | Token missing/invalid (also connection-level rejection) |
| -32001 | unknown display | Requested display id does not exist |
| -32002 | out of bounds | Coordinates/region fall outside the target display |
| -32003 | backend error | Screen capture or input injection backend failure |
| -32004 | permission denied | OS permission missing (e.g. macOS Screen Recording) |
| -32005 | unsupported | Method/capability not implemented on this platform or stage |

Error `data`, when present, is a JSON object with human-readable detail.

## Zero-install clients

No client program is required on the connecting machine: the protocol is plain TLS + WebSocket + JSON-RPC and is implementable with a standard library alone (manual SHA-256 fingerprint pin instead of CA verification, `Authorization: Bearer <token>` on the upgrade, one JSON-RPC message per text frame). See `docs/ZERO-INSTALL.md` for the information package and security posture, and `protocol/zero-install-client.py` for a complete Python 3 stdlib reference client. `rcc-cli` is an optional convenience, never a requirement.

## REST surface (v1.0, additive)

For request/response-style clients the agent also serves a plain **HTTPS REST surface** alongside the WebSocket listener — same pairing token, same self-signed certificate (one fingerprint pins both surfaces), same dispatcher (audit log + consent indicator). Default bind: the WebSocket address with the port bumped by one (`wss://host:9381` → `https://host:9382`); `--rest-listen` overrides, `--no-rest` disables. One request per connection (`Connection: close`); bodies and responses are JSON.

| Endpoint | Body | Result |
|---|---|---|
| `GET /ping` | — | `ping` result |
| `GET /displays` | — | `list_displays` result |
| `POST /screenshot` | `screenshot` params (empty body = defaults) | `screenshot` result |
| `POST /input` | `{"method":"<input method>","params":{...}}` or a JSON **array** of those (run in order, stop at first error) | the op's result, or `{"results":[...]}` for a batch |

Auth: `Authorization: Bearer <token>` on every request; wrong/missing → HTTP 401 with `{"error":{"code":-32000,...}}`. Success is HTTP 200 with the JSON-RPC `result` value; failures are HTTP 4xx/5xx with `{"error":{"code":<JSON-RPC code>,"message":"…"}}` — the protocol error codes are preserved in the body (mapping: invalid params/out-of-bounds → 400, auth → 401, permission denied → 403, unknown display/method → 404, unsupported → 501, backend/internal → 500). Every screenshot/input call is audited exactly as over WebSocket; each REST request counts as a session for its duration (the consent indicator reflects it).

## MCP server (controller side)

`rcc-cli mcp` runs a **Model Context Protocol server over stdio** (newline-delimited JSON-RPC) that exposes the ten methods above as MCP tools — MCP-capable agent frameworks connect with zero client code. The process connects to the agent as a normal RCC client (`--url`/`--token-file`/`--profile`, TOFU pin) and translates `tools/call` into JSON-RPC calls; `screenshot` returns an MCP image content block (`image/jpeg`, base64). Tool failures are reported as results with `isError: true` (MCP convention), never as protocol errors.

## Versioning

`ping` returns the agent's protocol version (`"1.0"` for this doc). Additive changes (new methods, new optional params) bump the minor version; breaking changes bump major and are avoided within v1.
