//! `botd` — the Aegis-MT daemon.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use botd::config::AegisConfig;
use botd::service::Daemon;
use clap::Parser;
use control_api::service::ControlService;
use tracing_subscriber::EnvFilter;

/// The Aegis-MT daemon.
#[derive(Debug, Parser)]
#[command(name = "botd", version, about = "Aegis-MT trading daemon")]
struct Args {
    /// Path to `aegis.toml`.
    #[arg(long, default_value = "aegis.toml")]
    config: String,

    /// Probe `GET /healthz` on the configured REST bind and exit.
    ///
    /// This is a shell-free healthcheck for the distroless image.
    #[arg(long)]
    healthcheck: bool,

    /// Replay recorded ticks and exit, without serving the API.
    #[arg(long)]
    replay: bool,

    /// Stop after this many replayed ticks.
    #[arg(long)]
    max_ticks: Option<u64>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if args.healthcheck {
        return run_healthcheck(&args.config);
    }

    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = AegisConfig::load(&args.config)?;
    tracing::info!(mode = config.mode.as_str(), "starting botd");

    let daemon = Arc::new(Daemon::new(config)?);

    if args.replay {
        let ticks = daemon.run_replay(args.max_ticks).await;
        let counters = daemon.orchestrator.counters().snapshot();
        daemon.audit.flush()?;
        tracing::info!(
            ticks,
            signals = counters.signals,
            orders = counters.orders,
            fills = counters.fills,
            vetoes = counters.vetoes,
            "replay finished"
        );
        return Ok(());
    }

    daemon.load_strategy()?;

    let token = botd::config::api_token()
        .ok_or_else(|| anyhow::anyhow!("AEGIS_API_TOKEN must be set to serve the control API"))?;

    let rest_addr: std::net::SocketAddr = daemon.config.server.bind.parse()?;
    let grpc_addr: std::net::SocketAddr = daemon.config.server.grpc_bind.parse()?;
    let service: Arc<dyn ControlService> = Arc::clone(&daemon.control) as Arc<dyn ControlService>;

    tracing::info!(%rest_addr, %grpc_addr, "serving the control API");

    let bridge_handle = Arc::clone(&daemon);
    let bridge = tokio::spawn(async move { bridge_handle.serve_bridge(shutdown_signal()).await });

    let rest = tokio::spawn(control_api::serve_rest(
        rest_addr,
        Arc::clone(&service),
        token.clone(),
        shutdown_signal(),
    ));
    let grpc = tokio::spawn(control_api::serve_grpc(
        grpc_addr,
        Arc::clone(&service),
        token.clone(),
        shutdown_signal(),
    ));

    let outcome = tokio::select! {
        result = rest => result.map_err(anyhow::Error::from).and_then(|r| r.map_err(anyhow::Error::from)),
        result = grpc => result.map_err(anyhow::Error::from).and_then(|r| r.map_err(anyhow::Error::from)),
        result = bridge => result.map_err(anyhow::Error::from).and_then(|r| r),
    };
    let _ = daemon.audit.flush();
    outcome
}

/// Probes the daemon's public `/healthz` endpoint with a raw HTTP/1.1 GET.
///
/// The distroless runtime has no shell or `curl`, so the healthcheck is this
/// binary mode. It loads only the non-secret config to discover the REST bind.
fn run_healthcheck(config_path: &str) -> anyhow::Result<()> {
    let config = AegisConfig::load(config_path)?;
    let bind: SocketAddr = config.server.bind.parse().map_err(|error| {
        anyhow::anyhow!(
            "invalid server.bind {:?} for healthcheck: {error}",
            config.server.bind
        )
    })?;
    let target = healthcheck_target(bind);
    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&target, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut response = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    while !response.contains(&b'\n') && response.len() < 1024 {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        response.extend_from_slice(&chunk[..read]);
    }
    let status_line = response
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let status = String::from_utf8_lossy(status_line);
    let status = status.trim_end_matches('\r');
    if status.starts_with("HTTP/1.1 200") || status.starts_with("HTTP/1.0 200") {
        Ok(())
    } else {
        anyhow::bail!("health endpoint returned {status:?}")
    }
}

/// Maps a wildcard bind address to the matching loopback address.
fn healthcheck_target(bind: SocketAddr) -> SocketAddr {
    if !bind.ip().is_unspecified() {
        return bind;
    }
    let loopback = match bind.ip() {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    };
    SocketAddr::new(loopback, bind.port())
}

/// Resolves when the process is asked to stop.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}
