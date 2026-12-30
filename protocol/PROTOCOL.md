# RCC Protocol (client ↔ agent) — v0.1

Status: M0 canonical reference. Wire encoding is finalized in M1 with the transport; method names and semantics are stable from this doc.

## Principles

- **Agent-agnostic.** Any client drives an RCC agent with the same protocol: BizAgent via a future MCP server, Hermes, OpenClaw, or a plain script. Non-MCP clients are first-class; the MCP layer is a thin adapter over this protocol, never a separate surface.
- **JSON-RPC 2.0.** Requests, responses, and errors follow JSON-RPC 2.0. Server-initiated events (e.g. `screen_changed` notifications) use JSON-RPC notifications; push/streaming is a v2 candidate — v1 is pull-only.
- **Remote-first.** The primary transport is network WebSocket over TLS with token authentication, designed in from the start. Localhost UDS/stdio exist as conveniences and use the exact same message stream.

## Transports

| Transport | Use | Security |
|---|---|---|
| `wss://` WebSocket over TLS | **Primary** — client on a different machine from the agent | TLS 1.2+; pairing token presented at handshake |
| Unix domain socket / stdio | Convenience for same-machine clients | Same token check (defense in depth); no TLS needed on-loopback |

The message stream is identical on all transports: newline-delimited or WebSocket-frame-delimited JSON-RPC messages (exact framing decided in M1).

## Authentication

- On first run the agent generates a **pairing token** and stores it locally with `0600` permissions (never in the repo).
- A client authenticates at connection setup by presenting the token (WS: `Authorization: Bearer <token>` header on the upgrade request; UDS/stdio: an `auth` message before any RPC). Details in `docs/SECURITY.md`.
- No token, wrong token, or expired token → connection rejected before any RPC is processed.

## Methods (v1)

All coordinate-bearing methods use **absolute screen coordinates** scoped to a display id, matching how humans and agents reason about the screen.

| Method | Params (summary) | Result (summary) |
|---|---|---|
| `ping` | — | `{ "version": "...", "agent": "rcc-agent" }` |
| `list_displays` | — | array of `{ id, x, y, width, height, scale_factor }` |
| `screenshot` | `{ display?, region?, format? ("jpeg"\|"webp"), quality? }` | `{ display, format, width, height, scale_factor, data_base64 }` |
| `mouse_move` | `{ display, x, y }` | `{}` |
| `mouse_click` | `{ display?, x?, y?, button ("left"\|"right"\|"middle"), count? }` | `{}` |
| `mouse_double_click` | `{ display?, x?, y? }` | `{}` |
| `mouse_drag` | `{ display, from: {x,y}, to: {x,y}, button? }` | `{}` |
| `scroll` | `{ display?, x?, y?, delta, direction ("up"\|"down"\|"left"\|"right") }` | `{}` |
| `key` | `{ key, modifiers? (subset of ctrl/alt/shift/super), direction? ("press"\|"release"\|"tap") }` | `{}` |
| `type_text` | `{ text }` | `{}` |

`display` omitted → primary display. Optional position omitted → current cursor position.

## Errors

Standard JSON-RPC error codes plus protocol-specific ones (final codes fixed in M1): auth failure (connection-level, pre-RPC), unknown display, coordinates out of bounds, capture/injection backend failure, permission denied (e.g. macOS screen-recording permission missing).

## Versioning

`ping` returns the agent's protocol version. Additive changes (new methods, new optional params) bump the minor version; breaking changes bump major and are avoided within v1.
