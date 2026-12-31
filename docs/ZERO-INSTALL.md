# RCC Zero-Install Connecting (v1)

Status: canonical design for connecting to an RCC agent **with nothing to download, find, or install on the connecting machine**. Operator requirement (2026-12-31): the user hands any general coding agent (Claude Code, Codex, Hermes Agent, AntiGravity, …) the information package below, and that agent bootstraps its own client on the spot using only the runtime it already has (bash/python/node). `rcc-cli` remains an optional convenience, never a requirement.

**2026-12-31 update — REST is now the simplest path.** The agent also serves a plain HTTPS REST surface (`GET /ping`, `GET /displays`, `POST /screenshot`, `POST /input`; same token, same certificate, same audit log — see `protocol/PROTOCOL.md` §REST surface), which needs no WebSocket framing at all: any runtime that can make a TLS HTTP request can drive the machine. The pairing prompt leads with REST and keeps the WebSocket JSON-RPC spec below as the documented alternative. `rcc-cli mcp` additionally exposes the same operations as an MCP (Model Context Protocol) stdio server for MCP-capable frameworks.

## 1. The information package

Everything the connecting agent needs fits in four values plus one protocol summary (the pairing prompt in `crates/rcc-app` embeds all of it):

| Item | Form | Notes |
|---|---|---|
| Endpoint | `wss://<IP>:<port>` (IP literal, not a hostname) | Hostnames often do not resolve across a LAN; the GUI copy-prompt substitutes the machine's LAN IP when it can detect one. |
| Pairing token | 43-char base64url string | Secret. Never printed, logged, or shared; the connecting agent should keep it in a temporary `0600` file (or memory) and delete it after pairing. |
| Expected TLS fingerprint | SHA-256, 64 lowercase hex chars | SHA-256 over the DER certificate. The connecting agent must compare and **stop on mismatch** before sending the token. |
| Protocol spec | The method table in `protocol/PROTOCOL.md` §Methods (reproduced in the pairing prompt) | Compact enough to embed verbatim in a prompt. |

## 2. Why no client program is needed

The wire protocol is deliberately boring — it is implementable with a standard library alone:

- **Transport:** WebSocket over TLS. The agent uses a self-signed certificate; the client disables CA verification and instead pins the expected SHA-256 fingerprint itself (compute SHA-256 over the peer's DER certificate and compare — stop on mismatch).
- **Auth:** the pairing token rides the WebSocket upgrade request as `Authorization: Bearer <token>`. Wrong/missing token → HTTP 401 before any RPC.
- **Framing:** one JSON-RPC 2.0 message per WebSocket text frame; integer request ids echoed verbatim; no batching, no server-initiated frames in v1.
- **Methods:** `ping`, `list_displays`, `screenshot`, `mouse_move`, `mouse_click`, `mouse_double_click`, `mouse_drag`, `scroll`, `key`, `type_text` — see `protocol/PROTOCOL.md` for exact shapes.

Nothing requires the `rcc-cli` crate or any RCC code on the connecting side. A client is roughly:

- **Python 3 (stdlib only):** `ssl` (fingerprint pin via `getpeercert(binary_form=True)` + `hashlib`) + a hand-rolled WebSocket handshake and frame codec (~70 lines of core; client→server frames must be masked, server→client frames are not). A complete working reference lives at `protocol/zero-install-client.py` in this repo — an agent can fetch it, or write its own from the method table.
- **Node.js:** global `WebSocket` (Node ≥ 21) for framing; the fingerprint pin needs a TLS option (`rejectUnauthorized: false` + a `secureConnect`-time cert check) or the `https` module for the fingerprint step.
- **bash/curl:** possible but awkward (no stdlib WebSocket); not recommended.

Rule of thumb: any agent that can write a ~100-line script can connect. If a future protocol version would break that (e.g. binary framing, required extensions), that is a v2 design regression against this requirement.

## 3. Security posture

- **Fingerprint check is mandatory and stop-on-mismatch:** the connecting agent verifies the certificate fingerprint *before* presenting the token. A mismatch means the endpoint is not the expected machine — stop and report, never send the token.
- **Token secrecy:** the token is a bearer secret for the whole machine. The connecting agent never prints, logs, or echoes it; store it in a `0600` temp file or pass via environment/stdin, and delete it when the session ends.
- **IP literal endpoint:** the prompt uses `wss://<ip>:<port>`; hostnames are noted only as an optional alternative.
- All other posture (loopback-default bind, consent indicator, audit log) is unchanged — see `docs/SECURITY.md`.

## 4. The pairing prompt

`crates/rcc-app`'s "Copy prompt for your AI agent" button produces the operator-facing embodiment of this design: real endpoint (LAN IP preferred), real token, real fingerprint, the compact method table inline, an explicit "nothing to install — write a tiny client in your own runtime" instruction, the stop-on-mismatch fingerprint check, and `rcc-cli` mentioned only as an optional convenience. The reference client URL is included as a shortcut, with the inline spec sufficient on its own.

## 5. Validation

`protocol/zero-install-client.py` is exercised end-to-end in the repo's validation flow: spawn `rcc-agent` (Xvfb on Linux), connect using only endpoint + token + fingerprint, then `ping` → `list_displays` → `screenshot` (JPEG saved and non-empty) → `mouse_click` → `type_text`, with every call landing in the agent's audit log. The same script, pointed at a real agent on the LAN (e.g. the Jobe XFCE box), is the zero-install field test.
