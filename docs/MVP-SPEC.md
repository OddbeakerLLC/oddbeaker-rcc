# RCC — MVP Specification (REST-only)

Date: 2026-12-31 · Status: **APPROVED by the operator 2027-01-01 — built** · Operator decisions on the five open questions (§12): **(Q1) WebSocket deleted entirely** — not dormant; the WS transport code paths were removed in the MVP build. **(Q2) MCP-over-HTTP implemented in the MVP** — the agent serves MCP itself at `POST /mcp` (same token, same dispatcher), alongside the `rcc-cli mcp` stdio bridge; both share one tool table (`rcc_core::mcp`). **(Q3) Auth as recommended** — per-request Bearer token + `GET /ping` as the verification step; no login/session exchange. **(Q4) REST stays on 9381** — the single listening port. **(Q5) macOS stays deferred** — no Mac work in the MVP. Supersedes, for MVP scope only, the transport decisions in `docs/2026-12-30-oddbeaker-rcc-spec.md` (that doc remains the v1 product spec; this doc defines the MVP delta). Scope source: operator-approved MVP scope relayed by hub 2026-12-31.

## 1. MVP definition (operator scope, verbatim)

- An installer for Windows and Linux, and eventually Mac, that installs the server component on the remote PC that we're going to be controlling from AI.
- The actual RCC program that lets the user decide whether it can be controlled locally or remotely and provides instructions (MCP-like instructions or REST API instructions) to hand off to an AI agent to allow the agent to control the computer remotely.
- The program installs itself in the system tray (or whatever the equivalent is on Linux or Mac) so that the user just has to go there, click an icon, and get a menu with some choices, just like it's doing right now.
- The program itself uses a REST API that uses an authentication token so that only whoever has the token can actually control the computer.
- The program needs to have some way of indicating that it is being controlled remotely.
- The REST API should consist of nothing more than: some kind of authentication sequence, a way to control the mouse cursor on the remote computer, a way to send keystrokes to the remote computer, a way to see how many screens the computer has and the contents of each or all screens.

Interpretation locked for this spec: **REST is the only network protocol in the MVP** (WebSocket cut per the prior hub design discussion); the tray app is the single user-facing artifact on the controlled machine; "MCP-like instructions" means the app can hand the agent MCP-shaped guidance, with MCP implemented as a thin adapter over the REST surface — not a second protocol.

## 2. Current state (baseline this spec builds on)

The MVP is largely **already built**; this spec describes it plus a small delta. What exists on `main` today (v0.1.4 tagged, CI green):

- **`rcc-app`** (G1): egui desktop app + tray icon hosting the agent in-process. Control-mode radio **Off / Local (127.0.0.1:9381) / Remote (0.0.0.0:9381)**, persisted in `<data-dir>/gui.json` (0600); token panel (masked display, reveal, copy, export handoff bundle, regenerate); "Connect from another computer" panel; **"Copy prompt for your AI agent"** button producing a ready-to-paste prompt with real URL/token/cert fingerprint (currently REST-first with a WS alternative); tray menu mirroring the radio + copy/open/quit; tray icon color = state (green idle / red session-active / gray disabled); close-to-tray; autostart toggle.
- **Installers**: Windows per-user Inno Setup (`RCC-<ver>-x64-setup.exe`, `%LOCALAPPDATA%\RCC`, HKCU autostart ON by default, unsigned with documented SmartScreen warning) (G2); Linux deb + AppImage with system-wide XDG autostart entry (G4). Both ship `rcc-app` (the tray program) plus headless `rcc-agent` and `rcc-cli`.
- **REST surface** (built 2026-12-31, currently paused under the HOLD): HTTPS on port 9382 (WS port + 1), same self-signed cert and same pairing token as the WS listener; `GET /ping`, `GET /displays`, `POST /screenshot`, `POST /input` (single op or ordered batch); constant-time Bearer check per request; every call flows through the same dispatcher as WS, so the audit log and consent indicator apply identically; JSON-RPC error codes preserved in the body with an HTTP status mapping.
- **WebSocket JSON-RPC transport** (the original protocol, port 9381): full ten-method surface, TOFU cert pinning, zero-install reference client. **Cut from the MVP** (see §10).
- **Consent/indicator**: red banner per screen while a session is active (X11 override-redirect window; Windows topmost non-activatable window; macOS NSStatusItem menu-bar dot), plus the tray icon turning red.
- **Audit log**: JSONL `<data-dir>/audit.log` (0600) — every input/screenshot call with UTC timestamp, method, coarse params, outcome; `type_text` content never logged (length only); GUI toggle events recorded.
- **Platform backends**: Windows (SendInput + GDI capture), Linux/X11 (XTest + x11rb capture — the dev/test platform), macOS (CGEvent + CGDisplay, Phase A code landed, runtime validation deferred with all Apple items).
- **`rcc-cli`**: setup/pairing wizard (LAN discovery, token/bundle input, TOFU pin, profile storage), input subcommands, and an **MCP stdio server** (`rcc-cli mcp`) that bridges MCP tool calls to the agent.

## 3. Architecture

```
┌──────────────────────────── controlled PC ────────────────────────────┐
│  rcc-app (tray program)                                               │
│    ├─ in-process agent: REST server (HTTPS) + platform backend        │
│    │    (screen capture + mouse/keyboard injection)                   │
│    ├─ tray icon + menu (control mode, token, instructions, quit)      │
│    ├─ consent indicator (red banner per screen while controlled)      │
│    └─ audit log (local JSONL)                                         │
└──────────────────────────────┬────────────────────────────────────────┘
                               │ HTTPS REST (Bearer token)
┌──────────────────────────────▼────────────────────────────────────────┐
│  AI agent on another machine (any runtime; no RCC install required)   │
└───────────────────────────────────────────────────────────────────────┘
```

One program on the controlled machine (`rcc-app`), one network surface (HTTPS REST), one secret (the pairing token). The headless `rcc-agent` binary remains available as the same server without a GUI (servers/SSH boxes), but the MVP user path is installer → tray icon → done.

## 4. REST API surface (complete — nothing more)

Base: `https://<host>:<port>` (default port decision in §12/Q4). TLS: the agent's self-signed certificate; clients pin its SHA-256 fingerprint (TOFU) — the fingerprint is shown in the app and embedded in the handoff instructions. **Every** request must carry `Authorization: Bearer <token>`; a missing or wrong token gets `401` before any processing (constant-time comparison). There is no unauthenticated endpoint.

| # | Endpoint | Purpose | Maps to operator scope |
|---|---|---|---|
| 1 | `GET /ping` | Authentication sequence / liveness check: with a valid token returns `{"version":"1.0","agent":"rcc-agent"}`; wrong/missing token → `401`. This is the "am I paired?" step an agent runs first. | authentication sequence |
| 2 | `POST /input` | Mouse + keyboard control. Body is one operation `{"method":"<name>","params":{…}}` or a JSON array of operations executed in order (stop at first error). | control the mouse cursor; send keystrokes |
| 3 | `GET /displays` | `[{id, x, y, width, height, scale_factor}, …]` — how many screens and their geometry. | see how many screens |
| 4 | `POST /screenshot` | Contents of one screen (or a region). Body (optional): `{"display":<id>,"region":[x,y,w,h],"format":"jpeg","quality":1-100}`; empty body = full primary display. Returns a JSON object, not a raw image body: `{"display":<id>,"format":"jpeg","width":<w>,"height":<h>,"scale_factor":<f>,"data_base64":"<base64-encoded JPEG>"}` — decode `data_base64` to get the JPEG bytes. | contents of each or all screens |

Input operations accepted by `/input` (all mouse/keyboard, nothing else): `mouse_move {x,y[,display]}`, `mouse_click {[,button][,x,y][,count]}`, `mouse_double_click`, `mouse_drag {from,to[,button]}`, `scroll {delta,direction[,x,y]}`, `key {key[,modifiers][,direction]}`, `type_text {text}`. Coordinates are absolute pixels in the display's space (points on macOS). A single operation returns that operation's result (e.g. `{}`); a batch returns `{"results":[<result>, …]}` (one per operation, in order); a failure returns `{"error":{…},"completed":<n>}` where `n` is how many operations succeeded before the failure.

**"All screens"**: the MVP adds one convenience — `POST /screenshot` with `{"display":"all"}` returns a JSON array of per-display screenshot result objects (each shaped exactly like the single-display result above; small delta; today a client loops over `GET /displays`). This is the only API addition.

**Errors**: JSON-RPC error codes preserved in the body (`-32002` out of bounds, `-32004` permission denied, `-32005` capture failure, `-32602` bad params, …) with HTTP mapping 400/401/403/404/501/500. Documented in `protocol/PROTOCOL.md` §REST.

That is the entire API. No sessions, no streaming, no push, no config endpoints, no file transfer.

## 5. Authentication and security

- **Token**: 32-byte random, base64url, generated on first run, stored 0600 in the agent data dir; shown masked in the tray app with reveal/copy; **Regenerate** instantly invalidates the old token. Only token holders can control the machine — there is no other auth path.
- **Auth sequence** (MVP definition): the token is presented on every request via the `Authorization: Bearer` header; `GET /ping` is the explicit verification step. No login/exchange/session-key step — stateless per-request auth, hardest to get wrong. (If Tony wants a distinct login handshake, see §12/Q3.)
- **Transport**: TLS 1.2+ with a self-signed cert generated on first run; clients pin the SHA-256 fingerprint on first contact and refuse to send the token on mismatch (TOFU). One cert covers the whole REST surface.
- **Default bind**: Local mode = loopback only; Remote mode = all interfaces (the app shows a persistent red warning in Remote mode).
- **Audit**: every authenticated input/screenshot call is logged locally before the response returns (see §2). Not part of the wire API — purely local.
- **Secrets hygiene**: token never in the repo, never in logs; handoff bundle files are 0600.

## 6. Tray UX (the "menu with some choices")

Tray icon always present while the app runs (system tray on Windows; StatusNotifier/DBus on Linux; menu bar on macOS when Mac lands). Left/right-click opens the menu:

- **Control mode** (radio, persisted): Off — nothing listening; Local — loopback only (same-machine agents); Remote — LAN reachable (red warning shown in the window). Switching modes stops/starts the listener; a failed bind reverts to Off so the menu always reflects reality.
- **Launch at login** (checkbox; installer default ON).
- **Copy token**, **Copy prompt for your AI agent** (§8), **Open window** (full GUI: status line, token panel, connect panel, About), **Quit**.
- Icon color encodes state: green = enabled/idle, **red = currently being controlled**, gray = off.

The main window keeps: the state banner, control-mode radio, token panel (masked/reveal/copy/regenerate/export bundle), the "Connect from another computer" panel with this machine's REST URL and the controller-side instructions, and About.

## 7. Remote-control indicator (required by scope)

Two independent indicators, both already implemented:

1. **On-screen banner**: a red banner on every screen for the entire duration an authenticated client is actively controlling (mapped while sessions > 0, unmapped immediately after). X11: override-redirect window per screen. Windows: topmost non-activatable window. macOS: menu-bar dot (NSStatusItem).
2. **Tray icon turns red** while a session is active.

Every REST request counts as a session for its duration, so REST-driven control lights the banner exactly like any other client. The local user can always kill control from the tray (switch mode to Off — active sessions are closed immediately).

## 8. Handing control to an AI agent (instructions)

The tray app's **"Copy prompt for your AI agent"** button produces a single ready-to-paste prompt containing: the machine's REST URL (LAN IP form), the pairing token, the cert fingerprint with an explicit compare-and-stop-on-mismatch instruction, and a compact REST cookbook — the four endpoints with example requests, the input-operation table, the coordinate model, and the error codes. REST instructions are the primary form (per the locked interpretation; the WS alternative text is removed — §10).

For MCP-native agents, the MVP ships an MCP adapter so the agent gets native tools (`screenshot`, `mouse_move`, …) instead of hand-rolling HTTP: the existing `rcc-cli mcp` stdio bridge already does this and is the MVP's MCP story; an agent-side MCP-over-HTTP adapter (agent speaks MCP directly) is the follow-up option (§12/Q2). Either way the adapter is a thin layer over the same four REST endpoints — never a second control protocol.

Zero-install property preserved: the connecting machine needs nothing but the information package (URL + token + fingerprint) — any agent runtime with TLS + HTTP can drive the API; `rcc-cli` and the MCP adapter are conveniences, not requirements.

## 9. Installer matrix and platform scope

| Platform | Installer | Status in MVP |
|---|---|---|
| Windows | Per-user Inno Setup exe (`%LOCALAPPDATA%\RCC`, autostart ON, unsigned + documented SmartScreen warning; portable zip also published) | **Done** (G2) — MVP delta: none beyond §10 changes |
| Linux | deb (system-wide XDG autostart) + AppImage; portable zip | **Done** (G4) — MVP delta: none beyond §10 changes |
| macOS | Deferred indefinitely (operator decision 2026-12-31): no signing/notarization, no rented-Mac validation; the CGEvent/capture code stays as-is behind cfg | **Out of MVP**; "eventually Mac" = revisit when Tony reopens it |

Distribution: GitHub Releases (public repo). The installer installs the tray program (`rcc-app`) and sets autostart; headless `rcc-agent`/`rcc-cli` ride along in the same artifacts for advanced use.

## 10. Delta from current state (the actual build plan)

| # | Change | Where | Size |
|---|---|---|---|
| D1 | **Cut WebSocket from the MVP surface**: the copy-prompt, connect panel, PROTOCOL.md positioning, and handoff bundle present REST as the only protocol. WS code is not deleted in the MVP (it is landed, tested, and CI-covered); it becomes undocumented/internal, removable in a later cleanup if Tony confirms (§12/Q1). | rcc-app prompt/panel, docs, HandoffBundle | S |
| D2 | **`POST /screenshot` `display:"all"`** returning per-display results (§4). | rcc-agent rest.rs + core params | S |
| D3 | **Pairing prompt rewritten REST-only**: drop the WS alternative paragraph and the WS zero-install spec from the prompt; keep fingerprint-stop, token secrecy, the four-endpoint cookbook; mention the MCP adapter once. | rcc-app main.rs + tests | S |
| D4 | **MCP adapter decision** (§12/Q2): MVP ships with the existing `rcc-cli mcp` stdio bridge documented in the prompt; MCP-over-HTTP served by the agent is a stretch goal only if Tony wants it in the MVP. | docs / possibly rcc-agent | S–M |
| D5 | **Port consolidation** if WS is cut from the default posture: REST moves to 9381 (the single listening port) or stays on 9382 — Tony's call (§12/Q4). | rcc-agent defaults | S |
| D6 | **Docs realignment**: README/SECURITY/PROTOCOL.md/ZERO-INSTALL.md repositioned REST-first with WS as internal/legacy; SECURITY.md control list renumbered. | docs | S |

Not in the delta: backends, indicator, audit, tray, installers, token lifecycle, setup wizard — all exist and carry over unchanged.

## 11. Out of scope (MVP)

WebSocket as a user-facing protocol; macOS installers/validation; Wayland; streaming/push screenshots; accessibility-tree targeting; auto-update; signed/notarized binaries; multi-user/permission models beyond the single token; any REST endpoint beyond the four in §4.

## 12. Open questions for Tony (blocking only where noted)

1. **WebSocket fate**: cut from the MVP surface but keep the code dormant (recommended — zero risk, smallest diff), or delete the WS transport code entirely in the MVP? (D1)
2. **MCP shape**: is the existing `rcc-cli mcp` stdio bridge enough for "MCP-like instructions" in the MVP, or do you want the agent itself to serve MCP-over-HTTP now? (D4)
3. **Auth sequence**: per-request Bearer token + `GET /ping` as the verification step (recommended, stateless) — or do you want a distinct login step that exchanges the token for a short-lived session key?
4. **Ports**: if WS is cut from the default posture, should REST take over 9381 (one port, cleaner) or stay on 9382 (9381 stays reserved for the dormant WS)?
5. **macOS**: confirm "eventually Mac" stays deferred (no installer, no validation spend) until you reopen it.

## 13. Acceptance criteria (how we'll know the MVP is done)

1. Fresh Windows PC: run the installer → tray icon appears, autostart ON, mode radio works, token panel works.
2. Fresh Linux PC: install deb or run AppImage → same tray experience.
3. From another machine, using only the copied prompt's information package (no RCC software installed): an AI agent authenticates (`/ping` 401 without token, 200 with), lists displays, screenshots each and all screens, moves/clicks/drags/scrolls the mouse, sends keys and types text — all over the four REST endpoints.
4. While controlled: red banner visible on every screen, tray icon red; killing control from the tray immediately closes the session.
5. Wrong or missing token → 401 on every endpoint; audit log records every accepted call with `type_text` redacted.
6. Regenerating the token instantly invalidates the old one.
7. CI green on all legs; fmt/clippy clean; test suite green under Xvfb.
