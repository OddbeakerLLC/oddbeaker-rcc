# oddbeaker-rcc

Remote Computer Control (RCC) — give an AI agent the ability to control a computer the way a human does, or to observe a human's session and offer assistance.

v1 scope is exactly three capabilities, no more:

1. **See** — capture what is on the target computer's screen.
2. **Mouse** — move, click, double-click, drag, scroll.
3. **Keyboard** — type keys, including modifiers and unicode text.

## Layout

- `crates/rcc-core` — protocol types, transport-agnostic shared logic (no platform code).
- `crates/rcc-transport` — shared TLS WebSocket transport: agent listener (self-signed cert, token auth in the upgrade handshake) and client (TOFU cert pinning, request/response calls).
- `crates/rcc-agent` — daemon that runs on the **controlled** machine; owns screen capture and input injection behind one platform-backend trait (Windows SendInput / macOS CGEvent / Linux X11 XTest).
- `crates/rcc-cli` — thin client CLI speaking the JSON-RPC protocol; usable by any agent or script.
- `protocol/PROTOCOL.md` — the client ↔ agent wire protocol (JSON-RPC 2.0). Agent-agnostic: BizAgent via MCP is one client, but any agent (Hermes, OpenClaw, plain scripts) is first-class.
- `docs/SECURITY.md` — security model: pairing token, TLS, consent indicator, audit log.

## Transport

Primary path is **remote over the network from day one**: WebSocket over TLS with token authentication. Localhost UDS/stdio remain as conveniences for same-machine use but are not the primary path.

## Platforms

All three platforms (Windows / macOS / Linux) are in scope from M0 in a single codebase — no platform-specific forks of the core. Linux/X11 (XTest) is the development and testing platform first (Xvfb in CI gives real injection tests); Windows and macOS backends land in parallel where feasible. Wayland is deferred.

## License

MIT — chosen deliberately as the most permissive standard license (operator decision 2026-12-30): pure open source, give it away. See `LICENSE`.
