//! `botctl` — the command-line client for the Aegis-MT daemon.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

mod client;
mod output;

use client::RestClient;
use output::OutputFormat;

/// The Aegis-MT control CLI.
#[derive(Debug, Parser)]
#[command(name = "botctl", version, about = "Aegis-MT control client")]
struct Cli {
    /// Address of the daemon's REST API.
    #[arg(long, env = "AEGIS_API_URL", default_value = "http://127.0.0.1:8080")]
    url: String,

    /// Bearer token for the control API.
    #[arg(long, env = "AEGIS_API_TOKEN")]
    token: String,

    /// Output format. Accepted before or after the subcommand.
    #[arg(long, value_enum, default_value = "text", global = true)]
    output: OutputFormat,

    /// Shorthand for `--output json`.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

/// The command set, mirroring the control API.
#[derive(Debug, Subcommand)]
enum Command {
    /// Show the pipeline status.
    Status,
    /// Stop opening new positions.
    Pause,
    /// Resume trading.
    Resume,
    /// Close all positions, cancel pending orders, then pause.
    Flatten,
    /// Tail the log stream.
    Logs {
        /// Minimum level to show.
        #[arg(long, default_value = "info")]
        level: String,
        /// Stop after this many lines.
        #[arg(long)]
        count: Option<u64>,
    },
    /// Show the effective configuration.
    Config,
    /// Patch the risk configuration.
    Risk {
        /// Maximum lots for a single order.
        #[arg(long)]
        max_order_lots: Option<f64>,
        /// Maximum lots open on one symbol.
        #[arg(long)]
        max_symbol_lots: Option<f64>,
        /// Maximum lots open across the account.
        #[arg(long)]
        max_total_lots: Option<f64>,
        /// Minimum confidence an order must carry.
        #[arg(long)]
        min_confidence: Option<f64>,
        /// Maximum drawdown fraction (0..=1).
        #[arg(long)]
        max_drawdown_pct: Option<f64>,
        /// Maximum daily loss.
        #[arg(long)]
        max_daily_loss: Option<f64>,
        /// Maximum orders per risk window.
        #[arg(long)]
        max_orders_per_window: Option<u32>,
    },
    /// Validate a strategy file.
    Validate {
        /// Path to the strategy.
        #[arg(long)]
        strategy: String,
    },
    /// Run a strategy over recorded ticks.
    Backtest {
        /// Path to the strategy.
        #[arg(long)]
        strategy: String,
        /// Symbol whose recorded ticks to replay. Empty means every symbol.
        #[arg(long, default_value = "")]
        symbol: String,
        /// RNG seed.
        #[arg(long, default_value_t = 0)]
        seed: i64,
    },
    /// Arm live trading.
    ArmLive {
        /// Confirmation token.
        #[arg(long)]
        confirm: String,
    },
    /// Disarm live trading.
    DisarmLive,
    /// Show audit rows.
    Audit {
        /// Table to read.
        #[arg(long)]
        table: Option<String>,
        /// Maximum number of rows.
        #[arg(long, default_value = "20")]
        limit: u64,
        /// Filter by trace id.
        #[arg(long)]
        trace_id: Option<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: &Cli) -> Result<()> {
    let format = if cli.json {
        OutputFormat::Json
    } else {
        cli.output
    };
    let client = RestClient::new(&cli.url, &cli.token);

    match &cli.command {
        Command::Status => {
            let status = client.status().await?;
            output::emit(format, &status, |s| {
                println!("mode:        {}", s.mode);
                println!("arm state:   {}", s.arm_state);
                println!("paused:      {}", s.paused);
                println!("locked:      {}", s.locked);
                println!("backend:     {}", s.backend);
                println!("ticks:       {}", s.tick_count);
                println!("signals:     {}", s.signal_count);
                println!("orders:      {}", s.order_count);
                println!("fills:       {}", s.fill_count);
                println!("vetoes:      {}", s.veto_count);
                println!("uptime (ms): {}", s.uptime_ms);
                println!("version:     {}", s.version);
            });
        }
        Command::Pause => {
            let result = client.pause().await?;
            output::emit(format, &result, |r| {
                println!("paused: {}", r.paused);
                println!("detail: {}", r.detail);
            });
        }
        Command::Resume => {
            let result = client.resume().await?;
            output::emit(format, &result, |r| {
                println!("paused: {}", r.paused);
                println!("locked: {}", r.locked);
                println!("detail: {}", r.detail);
            });
        }
        Command::Flatten => {
            let result = client.flatten().await?;
            output::emit(format, &result, |r| {
                println!("closed: {}", r.closed);
                println!("detail: {}", r.detail);
            });
        }
        Command::Logs { level, count } => {
            client.tail_logs(level, *count).await?;
        }
        Command::Config => {
            let config = client.config().await?;
            output::emit(format, &config, |c| {
                println!("{c}");
            });
        }
        Command::Risk {
            max_order_lots,
            max_symbol_lots,
            max_total_lots,
            min_confidence,
            max_drawdown_pct,
            max_daily_loss,
            max_orders_per_window,
        } => {
            let patch = serde_json::json!({
                "max_order_lots": max_order_lots,
                "max_symbol_lots": max_symbol_lots,
                "max_total_lots": max_total_lots,
                "min_confidence": min_confidence,
                "max_drawdown_pct": max_drawdown_pct,
                "max_daily_loss": max_daily_loss,
                "max_orders_per_window": max_orders_per_window,
            });
            let result = client.patch_risk(&patch).await?;
            output::emit(format, &result, |c| {
                println!("{c}");
            });
        }
        Command::Validate { strategy } => {
            let result = client.validate(strategy).await?;
            output::emit(format, &result, |v| {
                println!("valid: {}", v.valid);
                for error in &v.errors {
                    println!("error: {error}");
                }
                if !v.subscriptions.is_empty() {
                    println!("subscriptions: {}", v.subscriptions.join(", "));
                }
            });
        }
        Command::Backtest {
            strategy,
            symbol,
            seed,
        } => {
            let report = client.backtest(strategy, symbol, *seed).await?;
            output::emit(format, &report, |r| {
                println!("signals: {}", r.signals);
                println!("orders:  {}", r.orders);
                println!("fills:   {}", r.fills);
                println!("vetoes:  {}", r.vetoes);
                println!("detail:  {}", r.detail);
            });
        }
        Command::ArmLive { confirm } => {
            let result = client.arm_live(confirm).await?;
            output::emit(format, &result, |r| {
                println!("arm state: {}", r.arm_state);
                println!("ttl (ms):   {}", r.ttl_ms);
                println!("detail:     {}", r.detail);
            });
        }
        Command::DisarmLive => {
            let result = client.disarm_live().await?;
            output::emit(format, &result, |r| {
                println!("arm state: {}", r.arm_state);
                println!("detail:     {}", r.detail);
            });
        }
        Command::Audit {
            table,
            limit,
            trace_id,
        } => {
            let rows = client
                .audit(table.as_deref(), *limit, trace_id.as_deref())
                .await?;
            output::emit(format, &rows, |rows| {
                for row in rows {
                    println!("[{}] {}", row.table, row.json);
                }
            });
        }
    }
    Ok(())
}
