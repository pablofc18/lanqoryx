mod config;
mod doctor;
mod monitor;
mod net;
mod store;
mod web;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use config::Config;
use monitor::classify::Status;

/// Home network health: connection monitor, device inventory and more.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Config file (default: ~/.config/lanqoryx/config.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the monitor daemon and the web UI.
    Run,
    /// Diagnose the connection once and explain what is wrong.
    Doctor {
        /// Also measure latency under load (~25 s, saturates the connection).
        #[arg(long)]
        bufferbloat: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let result = async {
        let cfg = Config::load(cli.config.as_deref())?;
        match cli.command {
            Command::Run => run(cfg).await.map(|()| ExitCode::SUCCESS),
            Command::Doctor { bufferbloat } => {
                let status = doctor::run(&cfg, bufferbloat).await?;
                Ok(if status == Status::Ok {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                })
            }
        }
    }
    .await;

    result.unwrap_or_else(|e| {
        eprintln!("error: {e:#}");
        ExitCode::FAILURE
    })
}

async fn run(cfg: Config) -> Result<()> {
    monitor::icmp::check_permission()?;
    let lan = match net::iface::detect().await {
        Ok(lan) => {
            tracing::info!(
                "LAN: {} {}/{} via {}",
                lan.ifname,
                lan.address,
                lan.prefix_len,
                lan.gateway
            );
            Some(lan)
        }
        Err(e) => {
            tracing::warn!("{e:#}; gateway probe disabled until restart");
            None
        }
    };

    let db_path = cfg.database_path()?;
    let store = store::Store::open(&db_path).await?;
    tracing::info!("database: {}", db_path.display());

    let probes = monitor::Probes::new(&cfg.monitor, lan.as_ref().map(|l| l.gateway))?;
    let live = monitor::new_live(lan, cfg.monitor.interval_secs, probes.thresholds);

    let state = web::AppState {
        store: store.clone(),
        live: live.clone(),
        interval_secs: cfg.monitor.interval_secs,
        bufferbloat_target: cfg
            .monitor
            .wan_targets
            .first()
            .copied()
            .unwrap_or([1, 1, 1, 1].into()),
        bufferbloat: Arc::new(Mutex::new(web::BufferbloatState::default())),
    };
    let listener = tokio::net::TcpListener::bind(cfg.listen)
        .await
        .with_context(|| format!("listening on {}", cfg.listen))?;
    tracing::info!("web UI: http://{}", cfg.listen);

    let monitor = tokio::spawn(monitor::run(cfg.monitor.clone(), probes, store, live));
    let server = axum::serve(listener, web::router(state)).with_graceful_shutdown(shutdown());

    server.await.context("web server")?;
    monitor.abort();
    tracing::info!("stopped");
    Ok(())
}

/// Resolves on Ctrl-C or SIGTERM (what systemd sends on stop).
async fn shutdown() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("installing SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
