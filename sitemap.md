# oddbeaker-rcc — sitemap

## Overview

Remote Computer Control (RCC): gives an AI agent the ability to control a computer the way a human does (see / mouse / keyboard — exactly three capabilities in v1). Rust Cargo workspace, single codebase targeting Windows (SendInput), macOS (CGEvent), and Linux X11 (XTest, the dev/testing platform; Wayland deferred). Remote-over-network is the primary transport from day one (WebSocket over TLS + pairing token); the JSON-RPC protocol is agent-agnostic (BizAgent MCP is one client among many). License: MIT (operator decision 2026-12-30). Remote: `ssh://git@github.com/OddbeakerLLC/oddbeaker-rcc.git` (branch `main`). Spec: hub `docs/2026-12-30-oddbeaker-rcc-spec.md` (v0.2, operator sign-off received).

## Structure

### Cargo.toml
Workspace root: members `crates/rcc-core`, `crates/rcc-transport`, `crates/rcc-agent`, `crates/rcc-cli`; shared workspace package metadata (version/edition/license).

### crates/rcc-core/src/lib.rs
Transport-agnostic protocol types: `PROTOCOL_VERSION` ("1.0"), v1 method-name constants, JSON-RPC 2.0 envelope structs (`Request`/`Response`/`RpcError`, serde), typed params/results (`DisplayInfo`, `ScreenshotParams`/`Result`, `Region`, `ImageFormat`), and the final v1 error codes (`codes` module: standard JSON-RPC + -32000..-32005). Unit tests.

### crates/rcc-transport/src/ (lib, server, client)
Shared TLS WebSocket transport. `server.rs`: TLS listener (self-signed identity generated on first run, stored 0600), token check (constant-time) inside the WS upgrade callback (401 pre-RPC), frame loop (one JSON-RPC message per text frame). `client.rs`: connect with TOFU cert pinning (custom rustls verifier; SHA-256 fingerprint; pin mismatch refused), `Connection::call` request/response, graceful `close()`. `lib.rs`: token generation (32 bytes base64url), 0600 file helpers, `PinStore` (known_hosts.json), default paths. Unit tests.

### crates/rcc-agent/src/ (main, lib, rpc, backend, backend/x11)
Agent daemon. `main.rs`: CLI args (`--listen` default 127.0.0.1:9381, `--data-dir`, `--print-token`), token/cert bootstrap, serve loop. `rpc.rs`: JSON-RPC dispatch — `ping`, `list_displays`, `screenshot` live; input methods return UNSUPPORTED until M2; blocking backend calls run via spawn_blocking. `backend.rs`: `PlatformBackend` trait + per-platform selection (non-Linux stubs return UNSUPPORTED). `backend/x11.rs`: Linux/X11 capture via pure-Rust x11rb — randr monitors (root-window fallback), `get_image` ZPixmap→RGB8 honoring server byte order + root visual masks, JPEG encode (quality 1..=100, default 80). Integration tests: `tests/transport_auth.rs` (no X needed) and `tests/x11_capture.rs` (Xvfb-gated, runs in CI under xvfb-run).

### crates/rcc-cli/src/main.rs
Reference non-MCP client: `ping`, `list-displays`, `screenshot` (`--display`, `--region x,y,w,h`, `--quality`, `-o out.jpg`); `--url` (default wss://127.0.0.1:9381), `--token-file`/`RCC_TOKEN_FILE`, `--pin-store` (default ~/.config/rcc/known_hosts.json); TOFU-pins the agent cert on first connect. Unit tests.

### protocol/PROTOCOL.md
Canonical wire protocol doc, **v1.0**: transports, final wire framing (one JSON-RPC message per WS text frame, integer ids, no batches), Bearer-token auth in the upgrade handshake, v1 method table, final error-code table, versioning.

### docs/SECURITY.md
Security model: threat model, pairing token (0600, never in repo), TLS cert strategy (pinned self-signed TOFU = v1 default; operator-supplied certs = future option), loopback-default bind, consent indicator, local audit log, platform permission notes.

### .github/workflows/ci.yml
CI matrix: fmt/clippy/build/test on ubuntu/windows/macos, plus a Linux Xvfb job (xvfb + libx11/libxtst) that runs the real capture tests under `xvfb-run`.

### README.md / LICENSE
README: scope, layout, transport, platform stance, MIT rationale. LICENSE: MIT (replaced the GPL-3 initial-commit license per operator decision).

## Key Integrations

- **BizAgent** — future MCP server crate wraps this protocol so BizAgent agents get screenshot/mouse/keyboard tools; the MCP layer is an adapter, not a separate surface.
- **Any agent (Hermes, OpenClaw, scripts)** — first-class clients of the same JSON-RPC protocol via rcc-cli or their own clients.

## Active Work

- **M1 (commit 9d431b9, pushed)** — transport + auth + Linux/X11 screenshot landed and smoke-tested end-to-end. Next: M2 (mouse + keyboard injection via XTest first, SendInput/CGEvent in parallel).

## Known Issues

- No Xvfb/X11 on the dev box — the Xvfb-gated X11 capture tests only execute in CI locally-skipped; an install approval for `xvfb` would enable local end-to-end capture testing.
- GitHub initial commit was GPL-3; replaced with MIT in M0 (operator decision). If the repo was ever cloned/forked under GPL before that commit, that snapshot remains GPL.
