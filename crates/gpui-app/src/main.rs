//! `aegis-desktop` — the M5 desktop client.
//!
//! By default it starts a dry-run `botd` in-process and opens the window.
//! Pass `--connect http://127.0.0.1:8080` to drive a running daemon instead
//! (the token comes from `AEGIS_API_TOKEN`).

use std::path::PathBuf;

use gpui_app::{client, view};

use clap::Parser;

/// The Aegis-MT desktop client.
#[derive(Debug, Parser)]
#[command(name = "aegis-desktop", version, about = "Aegis-MT desktop client")]
struct Args {
    /// Path to `aegis.toml` for the in-process mode.
    #[arg(long, default_value = "aegis.toml")]
    config: PathBuf,

    /// Connect to a running daemon over its REST API instead of running one
    /// in-process. The bearer token is read from `AEGIS_API_TOKEN`.
    #[arg(long)]
    connect: Option<String>,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    client::ensure_non_empty(
        args.connect.as_deref().unwrap_or("connect"),
        "the --connect URL",
    )?;
    view::run(args.config.as_path(), args.connect.as_deref())
}
