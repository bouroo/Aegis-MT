//! `botd` — the Aegis-MT daemon.

use std::path::Path;
use std::sync::Arc;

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

    /// Replay recorded ticks and exit, without serving the API.
    #[arg(long)]
    replay: bool,

    /// Stop after this many replayed ticks.
    #[arg(long)]
    max_ticks: Option<u64>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let config = AegisConfig::load(&args.config)?;
    tracing::info!(mode = config.mode.as_str(), "starting botd");

    let daemon = Arc::new(Daemon::new(config)?);

    if args.replay {
        let ticks = daemon.run_replay(args.max_ticks).await;
        let counters = daemon.orchestrator.counters().snapshot();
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
        shutdown_signal(),
    ));

    tokio::select! {
        result = rest => result??,
        result = grpc => result??,
        result = bridge => result??,
    }
    Ok(())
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

/// Keeps the `Path` import meaningful for readers of this file.
#[allow(dead_code)]
fn _uses_path(p: &Path) -> bool {
    p.exists()
}
