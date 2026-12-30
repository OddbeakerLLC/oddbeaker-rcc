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

### crates/rcc-agent/src/ (main, lib, rpc, backend, backend/x11, backend/win_input, backend/windows_backend)
Agent daemon. `main.rs`: CLI args (`--listen` default 127.0.0.1:9381, `--data-dir`, `--print-token`), token/cert bootstrap, serve loop. `rpc.rs`: JSON-RPC dispatch — `ping`, `list_displays`, `screenshot` plus all input methods (`mouse_move`, `mouse_click`, `mouse_double_click`, `mouse_drag`, `scroll`, `key`, `type_text`); blocking backend calls run via spawn_blocking. `backend.rs`: `PlatformBackend` trait (capture + input) + per-platform selection (macOS/other stubs return UNSUPPORTED). `backend/x11.rs`: Linux/X11 via pure-Rust x11rb — capture: randr monitors (root-window fallback), `get_image` ZPixmap→RGB8 honoring server byte order + root visual masks, JPEG encode (quality 1..=100, default 80); input (M2): XTest fake input — absolute pointer motion, button press/release (left/middle/right, count for multi-click), wheel scroll (buttons 4–7), key events with modifiers resolved through the server keymap (`get_keyboard_mapping`, keysym→keycode incl. shifted columns), `type_text` via per-char keysyms with automatic Shift; every input call ends with a roundtrip barrier so injection is processed before the connection closes. `backend/win_input.rs` (all platforms): pure input helpers shared by the Windows backend — virtual-desktop absolute-coordinate normalization (`* 65535 / (size-1)`, clamped), named-key→VK table mirroring the X11 keysym table, layout-independent letter/digit VK mapping; unit-tested on every platform. `backend/windows_backend.rs` (Windows, M3): SendInput input backend — `list_displays` via `EnumDisplayMonitors`/`GetMonitorInfoW` (monitor rects, scale_factor 1.0), absolute mouse motion over the virtual desktop (`MOUSEEVENTF_MOVE|ABSOLUTE|VIRTUALDESK`), bounds-checked points (`OUT_OF_BOUNDS`) / unknown display (`UNKNOWN_DISPLAY`) like X11, button down/up pairs (left/middle/right, count for multi-click), drag = move→down→move→up, wheel/hwheel scroll (±WHEEL_DELTA per click), `key` with modifiers (VK_SHIFT/CONTROL/MENU/LWIN, press order as given, release reversed) and scan codes via `MapVirtualKeyW`, single chars resolved through `VkKeyScanW` (layout-aware, auto-Shift; Ctrl/Alt-bound chars rejected), `type_text` via `KEYEVENTF_UNICODE` UTF-16 units (surrogate pairs included); partial `SendInput` submissions are `BACKEND_ERROR`. Screenshot stays `UNSUPPORTED` on Windows until the capture milestone. Integration tests: `tests/transport_auth.rs` (no X needed), `tests/x11_capture.rs` and `tests/x11_input.rs` (Xvfb-gated; run under `xvfb-run -s -noreset`).

### crates/rcc-cli/src/main.rs
Reference non-MCP client: `ping`, `list-displays`, `screenshot` (`--display`, `--region x,y,w,h`, `--quality`, `-o out.jpg`), plus a generic `call <method> [json-params]` subcommand (interim test client that drives any RPC method, e.g. the seven input methods, until they get dedicated subcommands); `--url` (default wss://127.0.0.1:9381), `--token-file`/`RCC_TOKEN_FILE`, `--pin-store` (default ~/.config/rcc/known_hosts.json); TOFU-pins the agent cert on first connect. Unit tests.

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

- **M1 (commit 9d431b9, pushed)** — transport + auth + Linux/X11 screenshot landed and smoke-tested end-to-end.
- **M2 (commit 2afa767, pushed)** — mouse + keyboard injection via XTest landed on Linux/X11 (all seven input methods wired through RPC; 10 Xvfb-gated injection tests).
- **M3 (Windows SendInput, commit b1f0666, pushed)** — Windows input backend landed (`backend/windows_backend.rs` + shared `backend/win_input.rs` helpers; `windows` crate 0.61, target-gated). Type-checked + clippy-clean against `x86_64-pc-windows-msvc` from the dev box; real injection still needs validation on Oddbeaker-03 (Windows 11). rcc-cli gained a generic `call` subcommand (commit 166f8e3, pushed) as the interim test client for input methods. Real-hardware validation procedure (step-by-step, for Tony) delivered to hub 2026-12-30. Remaining M2/M3 work: Windows screen capture (BitBlt/DXGI), dedicated input subcommands in rcc-cli (generic `call` covers testing meanwhile), real-hardware validation (Jobe XFCE device for X11; Oddbeaker-03 for SendInput), macOS CGEvent stays stubbed until Apple hardware exists.
- **Release binaries (tag v0.1.1, commit d72392e, pushed 2026-12-30)** — `.github/workflows/release.yml` builds release `rcc-agent`/`rcc-cli` for `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` on `v*` tags, attaches zips to a GitHub Release, and mirrors them to the artifacts-only `dist` branch. v0.1.0 (d5348fd) produced no dist branch ~1h after the tag push; likely cause found and fixed: aws-lc-sys (via rustls/tokio-rustls default features) needs NASM/CMake on Windows MSVC — removed from the tree entirely (ring provider only, which is what the code pins). v0.1.1 re-tagged to re-run the workflow; dist-branch recheck wake scheduled ~08:05Z. Meanwhile the operator has a working local Windows build (M3 input path validated in practice); screenshot is UNSUPPORTED on Windows until the capture milestone.

## Known Issues

- Local X testing now works: `xvfb` (+ libxtst-dev/libx11-dev) was installed on the dev box (operator-approved 2026-12-30); run the X11 suites with `xvfb-run -a -s "-noreset" cargo test --workspace`. `-noreset` matters: Xvfb resets (pointer to screen center, brief connect refusal) whenever its last client disconnects, which otherwise races transient backend connections.
- Windows backend is compile-verified only (cross `cargo check`/`clippy` for `x86_64-pc-windows-msvc`; full-workspace cross-check is blocked because aws-lc-sys's C can't cross-compile on this box — the Windows CI leg covers the full build). Real-hardware validation on Oddbeaker-03 is outstanding (procedure delivered to hub 2026-12-30): pointer motion/click/drag/scroll landing, `key`/`type_text` including Unicode text, multi-monitor virtual-desktop coordinates, elevated (UAC) windows (SendInput is blocked there by design → `BACKEND_ERROR`), and DPI: the agent has no DPI-awareness manifest yet, so monitor rects/coordinates may be virtualized on scaled displays — recommendation delivered: PerMonitorV2 manifest; decide finally during validation.
- X11 `type_text` can only type characters whose keysym is bound to a keycode in the server keymap; unbound characters (e.g. é on a bare Xvfb keymap) return `BACKEND_ERROR` (-32003). Expected X11 behavior (injection goes through the keymap); Windows `KEYEVENTF_UNICODE` types arbitrary text. Record which characters work on Jobe's real keymap during validation.
- GitHub initial commit was GPL-3; replaced with MIT in M0 (operator decision). If the repo was ever cloned/forked under GPL before that commit, that snapshot remains GPL.
