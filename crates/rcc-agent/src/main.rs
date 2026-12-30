//! rcc-agent — daemon on the controlled machine.
//!
//! Owns screen capture and input injection behind one platform-backend trait:
//! Windows (SendInput / BitBlt-DXGI), macOS (CGEvent / ScreenCaptureKit),
//! Linux X11 (XTest / XShm). Wayland is deferred.
//!
//! M0 skeleton: binary exists and reports version; transport, pairing and
//! backends land in M1/M2 (see protocol/PROTOCOL.md and docs/SECURITY.md).

fn main() {
    println!("rcc-agent {} (M0 skeleton — no transport yet)", env!("CARGO_PKG_VERSION"));
}
