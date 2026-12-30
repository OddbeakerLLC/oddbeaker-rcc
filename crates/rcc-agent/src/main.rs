//! rcc-agent — daemon on the controlled machine.
//!
//! M1: TLS WebSocket listener with pairing-token auth; dispatches `ping`,
//! `list_displays` and `screenshot` to the platform backend (Linux/X11 via
//! x11rb; Windows/macOS capture lands in later milestones). Input injection
//! (XTest/SendInput/CGEvent) is M2. See `rcc_agent::rpc` and `rcc_agent::backend`.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use rcc_transport::server::{serve, TlsIdentity};

#[derive(Parser, Debug)]
#[command(
    name = "rcc-agent",
    about = "RCC agent daemon (screen capture + input injection)"
)]
struct Args {
    /// Address:port to bind. Default is loopback-only; pass e.g.
    /// 0.0.0.0:9381 to accept remote clients (TLS + token still required).
    #[arg(long)]
    listen: Option<String>,
    /// Data directory for token + TLS identity (default: platform data dir).
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Print the pairing token to stdout (for copying to a client) and exit.
    #[arg(long)]
    print_token: bool,
}

fn data_dir(args: &Args) -> PathBuf {
    args.data_dir
        .clone()
        .or_else(rcc_transport::default_agent_data_dir)
        .expect("no platform data directory available; pass --data-dir")
}

fn main() {
    let args = Args::parse();
    let dir = data_dir(&args);
    std::fs::create_dir_all(&dir).expect("create data dir");

    let token =
        rcc_transport::load_or_generate_token(&dir.join("token")).expect("load/generate token");
    if args.print_token {
        println!("{token}");
        return;
    }

    let identity = TlsIdentity::load_or_generate(&dir).expect("load/generate TLS identity");
    let listen: SocketAddr = args
        .listen
        .unwrap_or_else(|| "127.0.0.1:9381".to_string())
        .parse()
        .expect("parse --listen addr:port");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(listen)
            .await
            .expect("bind listen address");
        eprintln!(
            "rcc-agent {} listening on wss://{listen}/ (protocol {}); token at {}; TLS cert fingerprint {}",
            env!("CARGO_PKG_VERSION"),
            rcc_core::PROTOCOL_VERSION,
            dir.join("token").display(),
            identity.fingerprint()
        );
        serve(listener, &identity, &token, rcc_agent::rpc::dispatch)
            .await
            .expect("server loop");
    });
}
