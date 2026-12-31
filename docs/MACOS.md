# macOS support

The macOS agent is implemented against the CoreGraphics C API (declared
directly in `crates/rcc-agent/src/backend/macos_backend.rs` — no bindings
crate on the capture/input path) and AppKit via `objc2` for the consent
indicator. **Status: compile-gated (Phase A).** The macos-latest CI leg builds
and unit-tests the code; runtime behavior has not yet been validated on real
Apple hardware (Phase B).

## What is implemented

- **Input injection** — `CGEventPost` to `kCGHIDEventTap`: absolute mouse
  motion, click/double-click (with `kCGMouseEventClickState` so double-clicks
  register), drag, line-based scroll, `key` via virtual keycodes (US layout
  table in `backend/macos_keys.rs`, unit-tested on every platform), and
  `type_text` via `CGEventKeyboardSetUnicodeString` (layout-independent,
  arbitrary Unicode — same approach as Windows `KEYEVENTF_UNICODE`).
- **Screen capture** — `CGDisplayCreateImage` → RGBA bitmap context → RGB8 →
  shared JPEG encoder. Region coordinates are honored at pixel precision.
- **TCC permission checks** — at startup the agent warns when Accessibility
  (`AXIsProcessTrusted`) or Screen Recording (`CGPreflightScreenCaptureAccess`)
  is not granted; input/screenshot calls return `PERMISSION_DENIED` (-32004)
  until granted. The agent never triggers the permission prompt itself.
- **Consent indicator** — an `NSStatusItem` menu-bar dot, visible while a
  remote session is active. AppKit is main-thread-only, so on macOS the server
  runs on a background thread and the indicator is driven on the main thread
  (`consent/macos_indicator.rs`).
- **launchd packaging** — `packaging/macos/com.oddbeaker.rcc-agent.plist`
  (LaunchAgent; the agent must run inside a logged-in GUI session — TCC and
  the window server are per-session, so no headless SSH-style daemon).

## Coordinate model (Retina)

All RPC coordinates are **points** in the global display space (what
`CGDisplayBounds` and CGEvent use). `list_displays` reports display rects in
points and `scale_factor` = pixels/points (2.0 on Retina). `screenshot`
regions are interpreted in points; the returned image is at native pixel
resolution with `width`/`height` in pixels and the same `scale_factor`, so
consumers can convert.

## Permissions (TCC)

Grant both to whatever context runs `rcc-agent` (Terminal, or the launchd
agent's owning session) in System Settings → Privacy & Security:

- **Accessibility** — required for input injection; without it the OS silently
  drops posted events, so the agent rejects input calls up front.
- **Screen Recording** — required for capture; without it
  `CGDisplayCreateImage` returns imagery without window contents, so the agent
  rejects screenshot calls up front.

Note: ad-hoc-signed or unsigned rebuilds change the binary's CDHash, which
re-triggers TCC prompts; a Developer ID signature makes grants persist
(Phase C decision).

## Known limitations / Phase B validation items

- Nothing has run on real macOS hardware yet: TCC prompts, injection landing,
  capture correctness, and the status-item indicator all need Phase B
  validation (rented/borrowed Mac).
- Scroll direction sign convention (positive = up/right) is unverified.
- `key` uses the US ANSI layout table; characters outside it fall back to the
  Unicode-string path. Non-US keyboard layouts are not resolved (no runtime
  layout query in Phase A).
- F-keys posted as virtual keycodes may trigger media/brightness actions
  depending on the "Use F1, F2, etc. as standard function keys" setting.
- The consent indicator is pumped between state checks (≤1 s latency); fine
  for an indicator, but not a general-purpose AppKit event loop.
- `CGDisplayCreateImage` is deprecated in favor of ScreenCaptureKit on recent
  macOS; it still works but a ScreenCaptureKit port is a possible follow-up.
- Multi-display ordering is derived by sorting display bounds (CG gives no
  ordering guarantee); ids are stable per call but may change when displays
  are rearranged.
