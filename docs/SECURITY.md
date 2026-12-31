# RCC Security Model

RCC grants remote screen capture and full input injection. That is inherently dual-use; the security model below is non-negotiable and ships with the feature, not after it.

## Threat model

- **Unauthorized remote control** — an attacker connects to the agent and drives the machine. Mitigated by: TLS-only network transport, pairing token required before any RPC, no anonymous mode.
- **Silent surveillance/control** — a legitimate client controls the machine without the human at the target knowing. Mitigated by: visible consent indicator, pause/kill from the target machine, local audit log.
- **Token theft** — token leaks from client or agent config. Mitigated by: `0600` file permissions, tokens never committed to any repo, token rotation on regeneration, TLS protects the token on the wire.

## Controls

1. **Pairing token.** The agent generates a random token on first run and stores it in its local config with `0600` permissions. Every connection must present it (WS upgrade header, or an `auth` message on local transports) and is rejected before any RPC is processed. Regenerating the token invalidates all existing clients.
2. **TLS-only network transport.** The network listener speaks TLS 1.2+ with a **self-signed certificate generated on first run and pinned by the client on first connect** (TOFU: the client stores the cert's SHA-256 fingerprint in its pin store; any later certificate change is refused with a clear mismatch error). This is the v1 default and requires no CA or operator setup. **Future option (not in v1):** operator-supplied certificates (real CA-signed or operator-generated cert/key passed to the agent) for environments that already run a PKI — the server config accepts any valid identity, so this is an additive flag, not a redesign. Plaintext network listeners are never enabled. The agent binds to loopback by default; exposing it to the network is an explicit operator choice (`--listen 0.0.0.0:...`) and still requires TLS + token. In the desktop app the same choice is the **Control mode** radio (Off / Local / Remote, persisted in `gui.json` in the data dir): Local = loopback only, Remote = all interfaces with a persistent on-screen security warning while selected.
3. **Consent/visibility indicator.** While a remote session is active, the agent shows a visible indicator (tray icon / menu bar item). The operator at the target machine can pause or kill the agent locally at any time; local pause/kill always wins over remote clients. **Implemented (M3):** the agent counts authenticated connections (transport session hooks) and, while the count is > 0, shows a red banner bar in the top-right corner of every screen — an override-redirect X11 window per screen on Linux, a topmost non-activatable window on Windows, and a menu-bar status item on macOS (compile-gated; runtime validation pending). The banner is informational; the operator can always stop the daemon locally (Ctrl+C / service stop / kill), which unmaps the banner and ends all remote control.
4. **Audit log.** Every input action and every screenshot request is appended to a local log on the target machine (timestamp, method, coarse parameters). The log stays on the target machine; it is not uploaded anywhere. **Implemented (M3):** JSONL at `<data-dir>/audit.log` (0600), one line per audited call with UTC timestamp, method, coarse params, and outcome (`ok` + `error` code). `type_text` content is deliberately never logged — only its length (`text_len`) — because typed text can contain passwords. Audit-write failures are reported on the agent console but never fail the RPC.
5. **Least privilege by default.** The agent enables only what v1 needs: capture + injection. No file access, no shell, no persistence beyond the daemon itself.
6. **No secrets in the repo.** Tokens, keys, and certs live only in local config files with restrictive permissions; nothing secret is ever committed.
7. **Setup/handoff secret handling.** The pairing UX keeps tokens out of the config JSON: `rcc-cli setup` writes the token to its own `0600` file under `~/.config/rcc/profiles/<name>.token` and the profile stores only the path. `rcc-agent handoff --out` writes the bundle (token + URL + cert fingerprint) `0600`; bundles are ephemeral handoff artifacts meant to be copied out-of-band and deleted, not stored long-term. The discovery probe never presents a token — it identifies agents by the protocol's unauthenticated-upgrade 401, so scanning leaks nothing.
8. **Unsigned distribution builds (v1, operator decision).** RCC ships unsigned in v1: no Windows code-signing certificate and no Apple Developer ID (Apple items deferred indefinitely). Consequences users should understand: Windows SmartScreen shows "Windows protected your PC" on the first run of the installer/app — this is the expected unsigned-binary warning, not a detected threat; verify downloads against the GitHub Release checksums and only distribute from the official Releases page. The installer is per-user (`%LOCALAPPDATA%\RCC`, HKCU Run key for autostart) and never requests elevation. Code signing remains an open operator decision for a future version.

## Platform permission notes

- **macOS**: Screen Recording and Accessibility permissions must be granted by the user; the agent detects and surfaces a clear error when missing rather than failing silently.
- **Windows**: no extra OS permission for SendInput/BitBlt, but the agent still shows the consent indicator.
- **Linux/X11**: XTest requires X11 access; the agent runs inside the user's X session. Wayland is deferred precisely because it restricts injection by design.

## Out of scope for v1 (explicitly)

- Multi-user/multi-session isolation, per-client capability scoping (v1 has one token = full v1 capability set), E2E encryption beyond TLS hop, and Wayland.
