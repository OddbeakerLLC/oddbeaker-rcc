# RCC Zero-Install Connecting (MVP)

Status: canonical design for connecting to an RCC agent **with nothing to download, find, or install on the connecting machine**. Operator requirement (2026-12-31): the user hands any general coding agent (Claude Code, Codex, Hermes Agent, AntiGravity, …) the information package below, and that agent bootstraps its own client on the spot using only the runtime it already has (bash/python/node). `rcc-cli` remains an optional convenience, never a requirement.

**2027-01-01 (MVP): REST is the only protocol.** The agent serves the four-endpoint HTTPS REST surface on port 9381 (`GET /ping`, `GET /displays`, `POST /screenshot`, `POST /input`, plus MCP-over-HTTP at `POST /mcp` — see `protocol/PROTOCOL.md`). The pre-MVP WebSocket JSON-RPC transport was removed entirely; any runtime that can make a TLS HTTP request can drive the machine.

## 1. The information package

Everything the connecting agent needs fits in four values plus one protocol summary (the pairing prompt in `crates/rcc-app` embeds all of it):

| Item | Form | Notes |
|---|---|---|
| Endpoint | `https://<IP>:<port>` (IP literal, not a hostname) | Hostnames often do not resolve across a LAN; the GUI copy-prompt substitutes the machine's LAN IP when it can detect one. |
| Pairing token | 43-char base64url string | Secret. Never printed, logged, or shared; the connecting agent should keep it in a temporary `0600` file (or memory) and delete it after pairing. |
| Expected TLS fingerprint | SHA-256, 64 lowercase hex chars | SHA-256 over the DER certificate. The connecting agent must compare and **stop on mismatch** before sending the token. |
| Protocol spec | The endpoint table in `protocol/PROTOCOL.md` (reproduced in the pairing prompt) | Compact enough to embed verbatim in a prompt. |

## 2. Why no client program is needed

The wire protocol is deliberately boring — it is implementable with a standard library alone:

- **Transport:** plain HTTPS request/response, one request per connection. The agent uses a self-signed certificate; the client disables CA verification and instead pins the expected SHA-256 fingerprint itself (compute SHA-256 over the peer's DER certificate and compare — stop on mismatch).
- **Auth:** the pairing token rides **every request** as `Authorization: Bearer <token>`. Wrong/missing token → HTTP 401 before anything is processed; `GET /ping` is the explicit verification step.
- **Endpoints:** `GET /ping`, `GET /displays`, `POST /screenshot` (JPEG, base64; `{"display":"all"}` for every screen), `POST /input` (one operation or an ordered batch of the seven mouse/keyboard operations) — see `protocol/PROTOCOL.md` for exact shapes.

Nothing requires the `rcc-cli` crate or any RCC code on the connecting side. A client is roughly:

- **Python 3 (stdlib only):** `ssl` + `http.client` (fingerprint pin via `getpeercert(binary_form=True)` + `hashlib`). A complete working reference lives at `protocol/zero-install-client.py` in this repo — an agent can fetch it, or write its own from the endpoint table.
- **Node.js:** the `https` module with `rejectUnauthorized: false` plus a `secureConnect`-time fingerprint check.
- **bash/curl:** `curl -k --cacert <pinned-cert.pem>` or `-k` with manual fingerprint verification also works for one-shot calls.

Rule of thumb: any agent that can write a ~50-line script can connect. If a future protocol version would break that (e.g. required extensions, session state), that is a v2 design regression against this requirement.

## 3. Security posture

- **Fingerprint check is mandatory and stop-on-mismatch:** the connecting agent verifies the certificate fingerprint *before* presenting the token. A mismatch means the endpoint is not the expected machine — stop and report, never send the token.
- **Token secrecy:** the token is a bearer secret for the whole machine. The connecting agent never prints, logs, or echoes it; store it in a `0600` temp file or pass via environment/stdin, and delete it when the session ends.
- **IP literal endpoint:** the prompt uses `https://<ip>:<port>`; hostnames are noted only as an optional alternative.
- All other posture (loopback-default bind, consent indicator, audit log) is unchanged — see `docs/SECURITY.md`.

## 4. The pairing prompt

`crates/rcc-app`'s "Copy prompt for your AI agent" button produces the operator-facing embodiment of this design: real endpoint (LAN IP preferred), real token, real fingerprint, the compact endpoint + operation table inline, an explicit "nothing to install" instruction, the stop-on-mismatch fingerprint check, and `rcc-cli`/MCP mentioned only as optional conveniences.

## 5. Validation

`protocol/zero-install-client.py` is exercised end-to-end in the repo's validation flow: spawn `rcc-agent` (Xvfb on Linux), connect using only endpoint + token + fingerprint, then `ping` → `list_displays` → `screenshot` (JPEG saved and non-empty) → `mouse_move`/`type_text`, with every call landing in the agent's audit log. The same script, pointed at a real agent on the LAN, is the zero-install field test.
