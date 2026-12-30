# oddbeaker-rcc — sitemap

## Overview

Remote Computer Control (RCC): gives an AI agent the ability to control a computer the way a human does (see / mouse / keyboard — exactly three capabilities in v1). Rust Cargo workspace, single codebase targeting Windows (SendInput), macOS (CGEvent), and Linux X11 (XTest, the dev/testing platform; Wayland deferred). Remote-over-network is the primary transport from day one (WebSocket over TLS + pairing token); the JSON-RPC protocol is agent-agnostic (BizAgent MCP is one client among many). License: MIT (operator decision 2026-12-30). Remote: `ssh://git@github.com/OddbeakerLLC/oddbeaker-rcc.git` (branch `main`). Spec: hub `docs/2026-12-30-oddbeaker-rcc-spec.md` (v0.2, operator sign-off received).

## Structure

### Cargo.toml
Workspace root: members `crates/rcc-core`, `crates/rcc-agent`, `crates/rcc-cli`; shared workspace package metadata (version/edition/license).

### crates/rcc-core/src/lib.rs
Transport-agnostic protocol types: v1 method-name constants (`ping`, `list_displays`, `screenshot`, `mouse_move`, `mouse_click`, `mouse_double_click`, `mouse_drag`, `scroll`, `key`, `type_text`) and JSON-RPC 2.0 envelope structs (`Request`/`Response`/`RpcError`) with unit tests. No platform code, no external deps yet (serialization lands with the M1 transport).

### crates/rcc-agent/src/main.rs
M0 stub binary (prints version). Will own screen capture + input injection behind one platform-backend trait.

### crates/rcc-cli/src/main.rs
M0 stub binary (prints version). Thin agent-agnostic JSON-RPC client.

### protocol/PROTOCOL.md
Canonical wire protocol doc: transports (wss/TLS primary, UDS/stdio convenience), token auth handshake, v1 method table (absolute coordinates per display), error classes, versioning.

### docs/SECURITY.md
Security model: threat model, pairing token (0600, never in repo), TLS-only network transport, consent indicator, local audit log, platform permission notes (macOS Screen Recording/Accessibility).

### .github/workflows/ci.yml
CI matrix: fmt/clippy/build/test on ubuntu/windows/macos, plus a Linux Xvfb job (xvfb + libx11/libxtst) wired for real injection tests from M1/M2.

### README.md / LICENSE
README: scope, layout, transport, platform stance, MIT rationale. LICENSE: MIT (replaced the GPL-3 initial-commit license per operator decision).

## Key Integrations

- **BizAgent** — future MCP server crate wraps this protocol so BizAgent agents get screenshot/mouse/keyboard tools; the MCP layer is an adapter, not a separate surface.
- **Any agent (Hermes, OpenClaw, scripts)** — first-class clients of the same JSON-RPC protocol via rcc-cli or their own clients.

## Active Work

- **M0 (this commit)** — skeleton in place: workspace + stub crates, PROTOCOL.md, SECURITY.md, CI matrix, MIT license. Next: M1 (transport + auth + Linux/X11 screenshot, Xvfb-testable).

## Known Issues

- No Rust toolchain on the dev machine yet — M0 files are written but `cargo check`/`cargo test` have not run locally; CI is the first real compile. Install request filed with hub.
- GitHub initial commit was GPL-3; replaced with MIT in M0 (operator decision). If the repo was ever cloned/forked under GPL before this commit, that snapshot remains GPL.
