//! rcc-agent — daemon on the controlled machine.
//!
//! TLS WebSocket listener with pairing-token auth; dispatches `ping`,
//! `list_displays`, `screenshot` and the seven input methods to the platform
//! backend (Linux/X11 via x11rb, Windows via SendInput/GDI; macOS stubbed).
//! M3 hardening: every input/screenshot call is appended to a local audit log
//! and a visible consent banner is shown while a remote session is active.
//! See `rcc_agent::rpc`, `rcc_agent::backend`, `rcc_agent::audit`,
//! `rcc_agent::consent` and docs/SECURITY.md.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use rcc_transport::server::{serve_with_hooks, SessionHooks, TlsIdentity};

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
    /// Data directory for token + TLS identity + audit log (default: platform data dir).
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

    // M3: local audit log for every input action and screenshot request.
    let audit = rcc_agent::audit::AuditLog::new(dir.join("audit.log"));
    let dispatcher = Arc::new(rcc_agent::rpc::Dispatcher::new(Some(audit)));

    // M3: consent indicator driven by authenticated-session count.
    let tracker = rcc_agent::consent::SessionTracker::new();
    let indicator = rcc_agent::consent::platform_indicator();
    match &indicator {
        Some(_) => eprintln!("rcc-agent: consent indicator active"),
        None => eprintln!(
            "rcc-agent: WARNING: no consent indicator available on this platform/display; \
             remote sessions will not be visibly indicated"
        ),
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(indicator) = indicator {
        let tracker_for_loop = Arc::clone(&tracker);
        let stop_for_loop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("rcc-consent".to_string())
            .spawn(move || {
                rcc_agent::consent::run_indicator_loop(tracker_for_loop, indicator, stop_for_loop);
            })
            .expect("spawn consent indicator thread");
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(listen)
            .await
            .expect("bind listen address");
        eprintln!(
            "rcc-agent {} listening on wss://{listen}/ (protocol {}); token at {}; audit log at {}; TLS cert fingerprint {}",
            env!("CARGO_PKG_VERSION"),
            rcc_core::PROTOCOL_VERSION,
            dir.join("token").display(),
            dir.join("audit.log").display(),
            identity.fingerprint()
        );
        let hooks = SessionHooks {
            on_connect: {
                let tracker = Arc::clone(&tracker);
                Arc::new(move || tracker.session_started())
            },
            on_disconnect: {
                let tracker = Arc::clone(&tracker);
                Arc::new(move || tracker.session_ended())
            },
        };
        serve_with_hooks(
            listener,
            &identity,
            &token,
            move |req| {
                let dispatcher = Arc::clone(&dispatcher);
                async move { dispatcher.dispatch(req).await }
            },
            Some(hooks),
        )
        .await
        .expect("server loop");
    });
}
