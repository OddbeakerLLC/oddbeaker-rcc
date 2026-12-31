//! rcc-agent — daemon on the controlled machine.
//!
//! TLS WebSocket listener with pairing-token auth; dispatches `ping`,
//! `list_displays`, `screenshot` and the seven input methods to the platform
//! backend (Linux/X11 via x11rb, Windows via SendInput/GDI, macOS via
//! CoreGraphics). M3 hardening: every input/screenshot call is appended to a
//! local audit log and a visible consent banner is shown while a remote
//! session is active. See `rcc_agent::rpc`, `rcc_agent::backend`,
//! `rcc_agent::audit`, `rcc_agent::consent` and docs/SECURITY.md.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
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
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Token handoff UI: print (or write) everything a consumer needs to pair
    /// with this agent — pairing token, URL, TLS cert fingerprint — plus
    /// ready-to-paste client snippets. Reads the same data dir as the daemon.
    Handoff {
        /// Also write a JSON handoff bundle here (0600) for out-of-band copy.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Host:port clients should use to reach this agent (defaults to the
        /// --listen bind address; replace the host when reaching remotely).
        #[arg(long)]
        advertise: Option<String>,
    },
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
    if let Some(Command::Handoff { out, advertise }) = &args.command {
        if let Err(e) = run_handoff(&dir, &token, out.clone(), advertise.as_deref()) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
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

    // macOS: warn at startup when the TCC permissions the backend needs are
    // missing (input calls return PERMISSION_DENIED until they are granted).
    #[cfg(target_os = "macos")]
    rcc_agent::backend::check_tcc_permissions();

    // M3: consent indicator driven by authenticated-session count. On macOS
    // the indicator is an NSStatusItem driven on the main thread (AppKit is
    // main-thread-only); the server moves to a background thread below.
    let tracker = rcc_agent::consent::SessionTracker::new();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(not(target_os = "macos"))]
    {
        let indicator = rcc_agent::consent::platform_indicator();
        match &indicator {
            Some(_) => eprintln!("rcc-agent: consent indicator active"),
            None => eprintln!(
                "rcc-agent: WARNING: no consent indicator available on this platform/display; \
                 remote sessions will not be visibly indicated"
            ),
        }
        if let Some(indicator) = indicator {
            let tracker_for_loop = Arc::clone(&tracker);
            let stop_for_loop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("rcc-consent".to_string())
                .spawn(move || {
                    rcc_agent::consent::run_indicator_loop(
                        tracker_for_loop,
                        indicator,
                        stop_for_loop,
                    );
                })
                .expect("spawn consent indicator thread");
        }
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let tracker_for_hooks = Arc::clone(&tracker);
    let server = async move {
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
                let tracker = Arc::clone(&tracker_for_hooks);
                Arc::new(move || tracker.session_started())
            },
            on_disconnect: {
                let tracker = Arc::clone(&tracker_for_hooks);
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
    };

    #[cfg(target_os = "macos")]
    {
        // AppKit (menu-bar consent indicator) must run on the main thread, so
        // the server moves to a background thread on macOS.
        let server_thread = std::thread::Builder::new()
            .name("rcc-server".to_string())
            .spawn(move || runtime.block_on(server))
            .expect("spawn server thread");
        rcc_agent::consent::macos_indicator::run_main_loop(Arc::clone(&tracker), Arc::clone(&stop));
        let _ = server_thread.join();
    }
    #[cfg(not(target_os = "macos"))]
    runtime.block_on(server);
}

/// Token handoff: print (and optionally write) everything a consumer needs to
/// pair with this agent. Reads the token + TLS identity from the same data dir
/// the daemon uses, so the values are the live ones — never regenerated here.
fn run_handoff(
    dir: &std::path::Path,
    token: &str,
    out: Option<PathBuf>,
    advertise: Option<&str>,
) -> Result<(), String> {
    let identity = TlsIdentity::load_or_generate(dir).map_err(|e| e.to_string())?;
    let listen = advertise
        .map(str::to_string)
        .unwrap_or_else(|| "127.0.0.1:9381".to_string());
    // A wildcard bind says nothing about how clients reach us; substitute the
    // machine's hostname so the printed URL is usable as-is in the common case.
    let host = match listen.split_once(':') {
        Some(("0.0.0.0", port)) | Some(("::", port)) | Some(("", port)) => {
            format!("{}:{port}", local_hostname())
        }
        _ => listen.clone(),
    };
    let url = format!("wss://{host}");
    let bundle =
        rcc_transport::HandoffBundle::new(url.clone(), token.to_string(), identity.fingerprint());

    let wrote_bundle = out.is_some();
    if let Some(path) = out {
        rcc_transport::write_private(&path, bundle.to_json_pretty().as_bytes())
            .map_err(|e| format!("write bundle {}: {e}", path.display()))?;
        println!("handoff bundle written to {} (0600)", path.display());
        println!();
    }

    println!(
        "RCC pairing handoff (protocol {})",
        rcc_core::PROTOCOL_VERSION
    );
    println!("  url:              {url}");
    println!("  pairing token:    {token}");
    println!("  cert fingerprint: {}", identity.fingerprint());
    println!("  token file:       {}", dir.join("token").display());
    println!();
    println!("Hand this to the consuming client (AI agent framework, rcc-cli, scripts):");
    println!("  rcc-cli setup --url {url}      # paste the token when asked");
    if wrote_bundle {
        println!("  rcc-cli setup --bundle <this bundle file>   # imports url + token");
    } else {
        println!("  rcc-agent handoff --out bundle.json         # write a bundle to copy instead");
    }
    println!("  then verify:  rcc-cli --url {url} ping");
    Ok(())
}

/// Best-effort local hostname for advertised URLs (wildcard binds only).
fn local_hostname() -> String {
    #[cfg(target_os = "windows")]
    {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".to_string())
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "localhost".to_string())
    }
}
