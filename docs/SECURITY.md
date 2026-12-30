# RCC Security Model

RCC grants remote screen capture and full input injection. That is inherently dual-use; the security model below is non-negotiable and ships with the feature, not after it.

## Threat model

- **Unauthorized remote control** — an attacker connects to the agent and drives the machine. Mitigated by: TLS-only network transport, pairing token required before any RPC, no anonymous mode.
- **Silent surveillance/control** — a legitimate client controls the machine without the human at the target knowing. Mitigated by: visible consent indicator, pause/kill from the target machine, local audit log.
- **Token theft** — token leaks from client or agent config. Mitigated by: `0600` file permissions, tokens never committed to any repo, token rotation on regeneration, TLS protects the token on the wire.

## Controls

1. **Pairing token.** The agent generates a random token on first run and stores it in its local config with `0600` permissions. Every connection must present it (WS upgrade header, or an `auth` message on local transports) and is rejected before any RPC is processed. Regenerating the token invalidates all existing clients.
2. **TLS-only network transport.** The network listener speaks TLS 1.2+ with a **self-signed certificate generated on first run and pinned by the client on first connect** (TOFU: the client stores the cert's SHA-256 fingerprint in its pin store; any later certificate change is refused with a clear mismatch error). This is the v1 default and requires no CA or operator setup. **Future option (not in v1):** operator-supplied certificates (real CA-signed or operator-generated cert/key passed to the agent) for environments that already run a PKI — the server config accepts any valid identity, so this is an additive flag, not a redesign. Plaintext network listeners are never enabled. The agent binds to loopback by default; exposing it to the network is an explicit operator choice (`--listen 0.0.0.0:...`) and still requires TLS + token.
3. **Consent/visibility indicator.** While a remote session is active, the agent shows a visible indicator (tray icon / menu bar item). The operator at the target machine can pause or kill the agent locally at any time; local pause/kill always wins over remote clients.
4. **Audit log.** Every input action and every screenshot request is appended to a local log on the target machine (timestamp, method, coarse parameters). The log stays on the target machine; it is not uploaded anywhere.
5. **Least privilege by default.** The agent enables only what v1 needs: capture + injection. No file access, no shell, no persistence beyond the daemon itself.
6. **No secrets in the repo.** Tokens, keys, and certs live only in local config files with restrictive permissions; nothing secret is ever committed.

## Platform permission notes

- **macOS**: Screen Recording and Accessibility permissions must be granted by the user; the agent detects and surfaces a clear error when missing rather than failing silently.
- **Windows**: no extra OS permission for SendInput/BitBlt, but the agent still shows the consent indicator.
- **Linux/X11**: XTest requires X11 access; the agent runs inside the user's X session. Wayland is deferred precisely because it restricts injection by design.

## Out of scope for v1 (explicitly)

- Multi-user/multi-session isolation, per-client capability scoping (v1 has one token = full v1 capability set), E2E encryption beyond TLS hop, and Wayland.
