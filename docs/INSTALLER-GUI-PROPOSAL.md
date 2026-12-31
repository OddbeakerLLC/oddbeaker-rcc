# RCC user-facing installer + GUI app — design proposal (v1 draft, 2026-12-31)

Status: **approved by the operator 2026-12-31** (egui + tray-icon; single `rcc-app` crate hosting the agent in-process; disable closes active sessions; autostart ON; unsigned v1; name "RCC", bundle id `com.oddbeaker.rcc`; Apple items deferred indefinitely). **G1 (Linux-first core) landed** — see the sitemap Active Work; G2 (Windows) and G4 (Linux packaging) are next, G3 (macOS) stays parked. Goal: an end user downloads RCC, installs it, flips one toggle, copies a pairing token into their AI agent framework, and the machine is controllable — with the existing security posture (TLS + token, consent indicator, audit log) intact.

## 0. Product shape (what ships)

One new workspace crate, `crates/rcc-app` — a desktop app that **hosts the agent in-process** (the rcc-agent serve loop moves behind a small library entry point; the `rcc-agent` binary stays for headless/CLI use). Single window + tray icon:

- **Enable/disable computer control** — a toggle that starts/stops the RPC listener. Off = no new connections and active sessions are closed (consent indicator clears, audit records the toggle). On = serving.
- **Pairing token panel** — shows the current token (masked by default, reveal button), a **Copy** button (clipboard), and the ready-to-paste consumer snippet / `HandoffBundle` export reusing the existing `rcc-transport::HandoffBundle` machinery from `rcc-agent handoff`.
- **Status line** — listening address, active-session count, last audit event.
- **About** — minimal: version, protocol version, license, link to docs.
- **Tray behavior** — close/minimize goes to tray per OS convention; tray menu mirrors the toggle + Copy Token + About; tray icon state doubles as a compact status (idle vs session-active).

The GUI is a friendly front-end over the exact pairing/token flow that already exists (`rcc-agent handoff`, `rcc-cli setup`, `HandoffBundle`); it introduces no new protocol surface.

## 1. Installer format per OS

| OS | Format | Notes |
|---|---|---|
| macOS | `.dmg` (drag-to-Applications) from a GHA `macos-latest` job | App bundle `RCC.app` contains `rcc-app`. Unsigned at first (Gatekeeper right-click-open workaround documented); signed + notarized once the open Apple Developer decision (from the macOS Phase C plan) is made. Launch-at-login via `SMAppService`/LaunchAgent (the agent must run inside a logged-in GUI session — TCC is per-session, per docs/MACOS.md). |
| Windows | Per-user `.exe` installer (Inno Setup or NSIS) + portable zip fallback | Installs to `%LOCALAPPDATA%\RCC` (no admin required), autostart via HKCU Run key. Code signing is an open decision (see §6); unsigned ships with a SmartScreen warning documented. |
| Linux | `.deb` + `.deb`-adjacent AppImage | AppImage is the GitHub-Releases-friendly artifact (matches the L4 packaging plan); `.deb` for Ubuntu/Debian. Autostart via `~/.config/autostart/rcc.desktop`. Wayland stays out of scope v1 (consistent with the spec). |

Distribution: **GitHub Releases first** (repo is now public, and the release pipeline already produces per-target zips — the installer jobs extend `release.yml`). Jobe and agent-framework channels consume the same release assets later; no separate channel infrastructure needed in v1. Auto-update: deferred (spec already defers it).

## 2. GUI approach — recommendation: egui + tray-icon (single small Rust binary)

Options considered:

- **Electron** — rejected: ~100MB+ runtime, Node toolchain in a pure-Rust repo, out of proportion to a three-control UI.
- **Tauri (v2)** — viable and prettier, but adds a webview dependency (WKWebView / WebView2 / webkit2gtk — three different renderers to validate), a frontend toolchain (Node/npm) to the build, and ~10–20MB per app. Overkill for a toggle + token + about screen.
- **Native per-OS (AppKit / Win32 / GTK)** — best polish, 3x the implementation and maintenance surface; not justified at this scope.
- **egui (eframe) + the `tray-icon` crate** — **recommended.** Pure Rust, no webview, no JS toolchain, one cross-platform codebase, binary stays in the single-digit-MB range (consistent with the repo's minimal-dependency posture — the macOS backend already declares CoreGraphics C APIs directly rather than pulling bindings). egui is more than adequate for a toggle, a token field, and an about box. `tray-icon` is the same crate Tauri uses, so tray behavior is battle-tested on all three OSes.
- **Tray-only (no window)** — the absolute-minimum fallback: everything as tray-menu items. Kept as a fallback if egui/tray integration hits a platform wall; the operator asked for a token *display*, which a real window does better.

Threading note (macOS): AppKit is main-thread-only and Phase A already runs the consent indicator on the main thread with the server backgrounded. In `rcc-app`, the GUI event loop owns the main thread and the agent server runs on a background thread — on macOS the **tray icon itself becomes the consent indicator** (red/highlighted while sessions > 0), replacing the NSStatusItem dot inside the app context; the standalone `rcc-agent` binary keeps the current NSStatusItem behavior. Windows and Linux keep the existing red banner windows, with the tray icon as an additional status surface.

## 3. Token lifecycle

- **Generation/storage** — first launch generates the 32-byte base64url token (existing `rcc-transport` helper) and stores it 0600-equivalent per OS: Linux/macOS 0600 file under the app data dir (macOS: file in `Application Support`, keychain optional later); Windows: file under `%APPDATA%\rcc` with user-only ACL (DPAPI wrapping optional hardening, later). Same layout the agent already uses, so `rcc-cli` profiles keep working unchanged.
- **Display/copy** — masked by default with a reveal toggle; Copy puts the raw token on the clipboard; a "copy consumer snippet" button reproduces the `rcc-agent handoff` paste-ready text; "Export bundle…" writes a 0600 `HandoffBundle` JSON for frameworks that accept it. The GUI never logs the token (audit log already redacts secrets; `type_text`-style discipline applies).
- **Rotation** — v1: manual "Regenerate token" button (mints a new token, old one dies instantly — connected clients fail 401 on next connect and must be re-paired). No auto-rotation schedule in v1.
- **Handoff to agent frameworks** — three paths, all already built: paste the token into a framework config; paste the ready-to-paste snippet; hand the framework the `HandoffBundle` (or point `rcc-cli setup --bundle` at it). The GUI's job is only to make these one click each.
- **Security posture unchanged** — TLS + TOFU pinning, loopback-default bind with an advanced setting for LAN bind, consent indicator while sessions are active, JSONL audit log. The GUI adds one new audit event type: `control_enabled` / `control_disabled` (toggle transitions), so the log shows when control was switched off as well as what was done while on.

## 4. Fit with existing M3/M4 work

- **Consent indicator (M3)** — reused as-is on Windows/Linux (banner windows); on macOS the app's tray icon subsumes the NSStatusItem dot inside the app. No protocol change.
- **Audit log (M3)** — reused as-is; gains the toggle events (§3).
- **rcc-cli / setup wizard (2026-12-31)** — unchanged and still the power-user/agent path; the GUI's pairing panel calls the same verification path (TOFU connect + ping) internally. LAN discovery (`--discover`) can become a GUI feature later if the operator wants controller-side pairing UX too — out of scope here; this app is the *agent-side* (controlled-machine) face.
- **M4 capture / M2-M3 input** — untouched; the app hosts the same backends.
- **Release pipeline** — installer jobs extend the existing `release.yml`/`build-release.sh` flow; v0.1.2 proved the dist-mirror mechanics.

## 5. Effort estimate and sequencing

Rough, part-time, assuming operator approval of the egui recommendation:

- **G1 — rcc-app core (Linux-first, the dev platform): ~2–3 days.** Crate skeleton, agent-as-library refactor (serve loop callable in-process), egui window + tray, toggle, token panel/copy, about, audit toggle events. Partially testable headless (logic/unit); real look-and-feel needs a real display (this box or Jobe).
- **G2 — Windows: ~1–2 days + Oddbeaker-03 validation.** egui/tray on Windows, Inno/NSIS installer, HKCU autostart, installer validation on Oddbeaker-03.
- **G3 — macOS: ~2–3 days + rented-Mac validation.** App bundle + dmg, SMAppService/LaunchAgent login item, tray-as-consent-indicator, TCC prompt flow from a GUI app. **Depends on the open Phase B/C decisions** (rental approval, signing/notarization) — G3 cannot complete without them.
- **G4 — Linux packaging: ~1 day.** deb + AppImage + autostart desktop entry (aligns with, and effectively delivers, the L4 packaging milestone).

Total: **~1.5–2 weeks part-time.** Suggested order: G1 → G2 → G4 → G3 (G3 gated on the macOS decisions; G4 is cheap and closes L4). This runs *after* the in-flight validation work (Windows token re-issue, Linux L1–L3 on real hardware) or interleaved with it — it does not block them.

## 6. Open decisions for the operator

1. **GUI toolkit** — egui + tray-icon (recommended) vs Tauri vs tray-only menu.
2. **Single app vs split** — GUI app hosting the agent in-process (recommended; `rcc-agent` binary remains for headless) vs a separate always-on agent service with the GUI as a controller only.
3. **Toggle semantics** — disable closes active sessions immediately (recommended) vs only refusing new ones until sessions drain.
4. **Autostart default** — launch-at-login ON by default after install (recommended, since the point is remote control) or opt-in.
5. **Signing** — Apple Developer Program $99/yr for signed/notarized dmg (already open from Phase C) and a Windows code-signing cert (~$100–400/yr) vs shipping unsigned with documented warnings in v1.
6. **App name/branding** — "RCC"? Bundle id `com.oddbeaker.rcc` assumed.
