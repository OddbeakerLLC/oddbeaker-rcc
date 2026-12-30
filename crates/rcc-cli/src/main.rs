//! rcc-cli — thin JSON-RPC client for oddbeaker-rcc.
//!
//! Agent-agnostic on purpose: any agent (BizAgent via a future MCP server,
//! Hermes, OpenClaw) or plain script can drive an rcc-agent through the same
//! documented protocol (protocol/PROTOCOL.md).
//!
//! M0 skeleton: binary exists and reports version; transport + auth land in M1.

fn main() {
    println!("rcc-cli {} (M0 skeleton — no transport yet)", env!("CARGO_PKG_VERSION"));
}
