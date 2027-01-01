# oddbeaker-rcc

Remote Computer Control (RCC) — give an AI agent the ability to control a computer the way a human does, or to observe a human's session and offer assistance.

v1 scope is exactly three capabilities, no more:

1. **See** — capture what is on the target computer's screen.
2. **Mouse** — move, click, double-click, drag, scroll.
3. **Keyboard** — type keys, including modifiers and unicode text.

## Layout

- `crates/rcc-core` — protocol types, transport-agnostic shared logic (no platform code).
- `crates/rcc-transport` — shared TLS + auth plumbing: the self-signed certificate identity, the TOFU cert-pinning REST client, token generation/`0600` storage, and the handoff bundle.
- `crates/rcc-agent` — daemon that runs on the **controlled** machine; owns screen capture and input injection behind one platform-backend trait (Windows SendInput / macOS CGEvent / Linux X11 XTest). `rcc-agent handoff` prints (or writes as a JSON bundle) everything a consumer needs to pair: token, URL, cert fingerprint. The serve loop is also a library (`rcc_agent::server`) so the GUI app can host the same agent in-process.
- `crates/rcc-app` — desktop app for end users on the **controlled** machine: egui window + tray icon over the in-process agent. The window is deliberately minimal: a "Select your mode for allowing control of this computer." heading with Off/Local/Remote radios, one large "Copy prompt for your AI agent" button, a listening-status line, and a compact About block. Everything else lives in the tray (enable/disable, launch-at-login, copy/regenerate/export the pairing token). Linux tray uses the pure-Rust `ksni` DBus backend (no GTK); Windows/macOS use tray-icon's native backends. The `rcc-agent` binary stays for headless use. Windows users: install via the per-user Inno Setup installer (`RCC-<version>-x64-setup.exe` from GitHub Releases — unsigned, so SmartScreen warns; "More info" → "Run anyway") or the portable zip. Linux users: install the `.deb` (menu entry + system-wide XDG autostart ON by default; needs glibc ≥ 2.31 — Ubuntu 20.04+, Debian 11+, Mint 20+) or run the AppImage (same glibc floor); the app's "Launch at login" toggle manages `~/.config/autostart/rcc.desktop` either way.
- `protocol/PROTOCOL.md` — the client ↔ agent wire protocol (HTTPS REST + MCP). Agent-agnostic: BizAgent via MCP is one client, but any agent (Hermes, OpenClaw, plain scripts) is first-class.
- `docs/SECURITY.md` — security model: pairing token, TLS, consent indicator, audit log.

## Transport

One protocol (MVP, operator-approved 2027-01-01): **HTTPS REST** on port 9381 — `GET /ping`, `GET /displays`, `POST /screenshot` (JPEG, base64; `{"display":"all"}` for every screen), `POST /input` (mouse + keyboard operations, single or ordered batch) — with the pairing token presented as `Authorization: Bearer` on every request and `GET /ping` as the verification step. The agent additionally serves **MCP-over-HTTP** at `POST /mcp` (same token; `initialize`/`tools/list`/`tools/call`). TLS uses the agent's self-signed certificate, pinned by SHA-256 fingerprint on first connect (TOFU). See `protocol/PROTOCOL.md`.

## Setup & pairing (zero to paired via UI, not config files)

1. **On the target machine** — run `rcc-agent` (bind `0.0.0.0:9381` for remote access), then `rcc-agent handoff [--out bundle.json] [--advertise host:port]` to print or write the pairing token, URL, and TLS cert fingerprint as a handoff bundle.
2. **On the controller** — paste the one-sentence prompt from the GUI's "Copy prompt for your AI agent" button (or `rcc-agent handoff`) into any AI agent; it connects over HTTPS REST/MCP with the token, no client install needed. A pure-Python-stdlib reference client lives at `protocol/zero-install-client.py`.

## Platforms

All three platforms (Windows / macOS / Linux) are in scope from M0 in a single codebase — no platform-specific forks of the core. Linux/X11 (XTest) is the development and testing platform first (Xvfb in CI gives real injection tests); Windows (SendInput/GDI) is hardware-validated; macOS (CoreGraphics) is implemented and compile-gated in CI, with runtime validation pending — see docs/MACOS.md. Wayland is deferred.

## License

MIT — chosen deliberately as the most permissive standard license (operator decision 2026-12-30): pure open source, give it away. See `LICENSE`.
