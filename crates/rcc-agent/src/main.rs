//! rcc-agent — daemon on the controlled machine.
//!
//! TLS WebSocket listener with pairing-token auth; dispatches `ping`,
//! `list_displays`, `screenshot` and the seven input methods to the platform
//! backend (Linux/X11 via x11rb, Windows via SendInput/GDI, macOS via
//! CoreGraphics). M3 hardening: every input/screenshot call is appended to a
//! local audit log and a visible consent banner is shown while a remote
//! session is active. The serve loop lives in the library
//! (`rcc_agent::server`) so the GUI app can host the same agent in-process;
//! this binary is the headless/CLI shell. See `rcc_agent::rpc`,
//! `rcc_agent::backend`, `rcc_agent::audit`, `rcc_agent::consent` and
//! docs/SECURITY.md.

use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::sync::Arc;

use clap::{Parser, Subcommand};
use rcc_agent::server::{local_hostname, AgentConfig};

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
    /// Address:port for the REST surface (HTTPS; GET /ping, GET /displays,
    /// POST /screenshot, POST /input — same token + cert). Default: the
    /// --listen address with the port number incremented by one.
    #[arg(long)]
    rest_listen: Option<String>,
    /// Disable the REST surface (WebSocket only).
    #[arg(long, default_value_t = false)]
    no_rest: bool,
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

    let listen: std::net::SocketAddr = args
        .listen
        .unwrap_or_else(|| "127.0.0.1:9381".to_string())
        .parse()
        .expect("parse --listen addr:port");
    let rest_listen: Option<std::net::SocketAddr> = if args.no_rest {
        None
    } else {
        match &args.rest_listen {
            Some(raw) => Some(raw.parse().expect("parse --rest-listen addr:port")),
            // Default: the WebSocket address with the port bumped by one
            // (9381 → 9382). A port-65535 bind falls back to REST disabled.
            None => listen
                .port()
                .checked_add(1)
                .map(|port| std::net::SocketAddr::new(listen.ip(), port)),
        }
    };

    // macOS: warn at startup when the TCC permissions the backend needs are
    // missing (input calls return PERMISSION_DENIED until they are granted).
    #[cfg(target_os = "macos")]
    rcc_agent::backend::check_tcc_permissions();

    // `mut` is only exercised on non-macOS (`handle.wait()`); on macOS the
    // main thread is taken over by the AppKit indicator loop instead.
    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut handle = rcc_agent::server::start_agent(AgentConfig {
        listen,
        rest_listen,
        data_dir: dir,
    })
    .unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });

    #[cfg(target_os = "macos")]
    {
        // AppKit (menu-bar consent indicator) must run on the main thread; the
        // server is already on its own background thread (see `server`).
        rcc_agent::consent::macos_indicator::run_main_loop(
            handle.tracker(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
    }
    #[cfg(not(target_os = "macos"))]
    handle.wait();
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
    let identity =
        rcc_transport::server::TlsIdentity::load_or_generate(dir).map_err(|e| e.to_string())?;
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
    // The REST surface defaults to the WebSocket port + 1 (see main); the
    // handoff prints it so consumers can pick the simpler HTTP surface.
    let rest_url = listen
        .split_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .and_then(|port| port.checked_add(1))
        .map(|port| {
            format!(
                "https://{}:{port}",
                host.rsplit_once(':').map(|(h, _)| h).unwrap_or(&host)
            )
        });
    let mut bundle =
        rcc_transport::HandoffBundle::new(url.clone(), token.to_string(), identity.fingerprint());
    bundle.rest_url = rest_url.clone();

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
    if let Some(rest) = &rest_url {
        println!("  rest url:         {rest}");
    }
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
