# oddbeaker-rcc

Remote Computer Control (RCC) — give an AI agent the ability to control a computer the way a human does, or to observe a human's session and offer assistance.

v1 scope is exactly three capabilities, no more:

1. **See** — capture what is on the target computer's screen.
2. **Mouse** — move, click, double-click, drag, scroll.
3. **Keyboard** — type keys, including modifiers and unicode text.

## Layout

- `crates/rcc-core` — protocol types, transport-agnostic shared logic (no platform code).
- `crates/rcc-transport` — shared TLS WebSocket transport: agent listener (self-signed cert, token auth in the upgrade handshake) and client (TOFU cert pinning, request/response calls).
- `crates/rcc-cli` — thin client CLI speaking the JSON-RPC protocol; usable by any agent or script. Includes the `setup` wizard (discover/pair/verify/save a named profile) so a user goes from zero to a paired session without hand-editing config.
- `crates/rcc-agent` — daemon that runs on the **controlled** machine; owns screen capture and input injection behind one platform-backend trait (Windows SendInput / macOS CGEvent / Linux X11 XTest). `rcc-agent handoff` prints (or writes as a JSON bundle) everything a consumer needs to pair: token, URL, cert fingerprint. The serve loop is also a library (`rcc_agent::server`) so the GUI app can host the same agent in-process.
- `crates/rcc-app` — desktop app for end users on the **controlled** machine: egui window + tray icon over the in-process agent. One toggle enables/disables computer control (disable closes active sessions immediately), the token panel shows (masked, reveal)/copies/exports the pairing token and regenerates it, a status line shows listener + active sessions + last audit event, and a "Launch at login" toggle manages autostart (Windows: HKCU Run key; the Windows installer pre-sets it ON). Linux tray uses the pure-Rust `ksni` DBus backend (no GTK); Windows/macOS use tray-icon's native backends. The `rcc-agent` binary stays for headless use. Windows users: install via the per-user Inno Setup installer (`RCC-<version>-x64-setup.exe` from GitHub Releases — unsigned, so SmartScreen warns; "More info" → "Run anyway") or the portable zip. Linux users: install the `.deb` (menu entry + system-wide XDG autostart ON by default) or run the AppImage; the app's "Launch at login" toggle manages `~/.config/autostart/rcc.desktop` either way.
- `protocol/PROTOCOL.md` — the client ↔ agent wire protocol (JSON-RPC 2.0). Agent-agnostic: BizAgent via MCP is one client, but any agent (Hermes, OpenClaw, plain scripts) is first-class.
- `docs/SECURITY.md` — security model: pairing token, TLS, consent indicator, audit log.

## Transport

Primary path is **remote over the network from day one**: WebSocket over TLS with token authentication. Localhost UDS/stdio remain as conveniences for same-machine use but are not the primary path. For request/response-style clients the agent also serves a plain **HTTPS REST surface** alongside the WebSocket listener (`GET /ping`, `GET /displays`, `POST /screenshot`, `POST /input` on the WebSocket port + 1 by default — same token, same certificate, same audit log; see `protocol/PROTOCOL.md` §REST surface), and `rcc-cli mcp` exposes the same operations as an **MCP (Model Context Protocol) server over stdio** so MCP-capable agent frameworks connect with zero client code.

## Setup & pairing (zero to paired via UI, not config files)

1. **On the target machine** — run `rcc-agent` (bind `0.0.0.0:9381` for remote access), then `rcc-agent handoff [--out bundle.json] [--advertise host:port]` to print or write the pairing token, URL, and TLS cert fingerprint as a handoff bundle.
2. **On the controller** — run `rcc-cli setup`: discover agents on the LAN (`--discover --cidr a.b.c.d/24` probes TCP 9381 + TLS + the protocol's unauthenticated-upgrade 401), paste the token (or point at a token/bundle file), watch the TOFU pin + `ping` + `list_displays` verification, and a named profile is saved to `~/.config/rcc/config.json` (token in its own `0600` file under `profiles/`).
3. **Use it** — `rcc-cli --profile <name> ping`, or just `rcc-cli ping` when the profile is the default. No `--url`/`--token-file` flags needed anymore.

## Platforms

All three platforms (Windows / macOS / Linux) are in scope from M0 in a single codebase — no platform-specific forks of the core. Linux/X11 (XTest) is the development and testing platform first (Xvfb in CI gives real injection tests); Windows (SendInput/GDI) is hardware-validated; macOS (CoreGraphics) is implemented and compile-gated in CI, with runtime validation pending — see docs/MACOS.md. Wayland is deferred.

## License

MIT — chosen deliberately as the most permissive standard license (operator decision 2026-12-30): pure open source, give it away. See `LICENSE`.
