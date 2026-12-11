mod config;
mod doctor;
mod inventory;
mod monitor;
mod net;
mod notify;
mod store;
mod upnp;
mod web;
mod wifi;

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
    /// Show your public IP, CGNAT status and ports opened on the router through `UPnP`.
    Ports,
    /// Discover the devices on your network and list them.
    Devices {
        /// Seconds to listen for answers.
        #[arg(long, default_value_t = 8)]
        wait: u64,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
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
            Command::Ports => ports(&cfg).await.map(|()| ExitCode::SUCCESS),
            Command::Devices { wait, json } => {
                devices(&cfg, wait, json).await.map(|()| ExitCode::SUCCESS)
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
    let notifier = notify::Notifier::new(&cfg.notify)?;
    let inventory = inventory::new_shared(
        inventory::identity::Inventory::load(store.devices().await?, store.device_macs().await?),
        &cfg.inventory,
        lan.as_ref(),
    );
    let inventory_task = match (&lan, cfg.inventory.enabled) {
        (Some(lan), true) => Some(tokio::spawn(inventory::run(
            cfg.inventory.clone(),
            lan.clone(),
            store.clone(),
            notifier.clone(),
            inventory.clone(),
        ))),
        _ => None,
    };
    let live = monitor::new_live(lan.clone(), cfg.monitor.interval_secs, probes.thresholds);

    let exposure = upnp::audit::new_shared(cfg.exposure.enabled && lan.is_some());
    let exposure_task = match (&lan, cfg.exposure.enabled) {
        (Some(lan), true) => Some(tokio::spawn(upnp::audit::run(
            cfg.exposure.clone(),
            lan.clone(),
            store.clone(),
            notifier.clone(),
            exposure.clone(),
            inventory.clone(),
        ))),
        _ => None,
    };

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
        inventory,
        exposure,
        wifi_url: wifi::lan_url(cfg.listen, lan.as_ref().map(|l| l.address.into())),
    };
    let listener = tokio::net::TcpListener::bind(cfg.listen)
        .await
        .with_context(|| format!("listening on {}", cfg.listen))?;
    tracing::info!("web UI: http://{}", cfg.listen);

    let monitor = tokio::spawn(monitor::run(cfg.monitor.clone(), probes, store, live));
    let server = axum::serve(listener, web::router(state)).with_graceful_shutdown(shutdown());

    server.await.context("web server")?;
    monitor.abort();
    for t in [inventory_task, exposure_task].into_iter().flatten() {
        t.abort();
    }
    tracing::info!("stopped");
    Ok(())
}

async fn ports(cfg: &Config) -> Result<()> {
    let lan = net::iface::detect().await?;
    eprintln!("Checking your public IP and asking the router over UPnP...");
    let (snap, cgnat) = upnp::audit::check_once(&cfg.exposure, lan).await?;
    match (snap.public_ip, &snap.public_ip_error) {
        (Some(ip), _) => println!("Public IP: {ip}"),
        (None, Some(e)) => println!("Public IP: unknown ({e})"),
        (None, None) => println!("Public IP: unknown"),
    }
    match &snap.upnp {
        None => {
            match &snap.upnp_error {
                Some(e) => println!("UPnP: error, {e}"),
                None => println!(
                    "UPnP: your router does not answer UPnP requests, so devices cannot open \
                     ports on it by themselves. That is the safer setting."
                ),
            }
            println!("Carrier-grade NAT: cannot tell without UPnP");
        }
        Some(u) => {
            println!(
                "UPnP: answered by {}",
                u.gateway_name.as_deref().unwrap_or("the router")
            );
            if let Some(wan) = u.wan_ip {
                println!("Router WAN address: {wan}");
            }
            println!(
                "Carrier-grade NAT: {}",
                match cgnat {
                    Some(true) =>
                        "yes, your ISP shares a public IP; inbound connections cannot reach you",
                    Some(false) => "no",
                    None => "unknown",
                }
            );
            if u.mappings.is_empty() {
                println!("\nNo ports are open to the internet through UPnP.");
            } else {
                println!(
                    "\n{:<10} {:<16} {:<10} DESCRIPTION",
                    "PORT", "DEVICE", "TO PORT"
                );
                for m in &u.mappings {
                    println!(
                        "{:<10} {:<16} {:<10} {}{}",
                        format!("{}/{}", m.external_port, m.protocol),
                        m.internal_client,
                        m.internal_port,
                        m.description,
                        if m.enabled { "" } else { " (disabled)" }
                    );
                }
            }
        }
    }
    Ok(())
}

async fn devices(cfg: &Config, wait: u64, json: bool) -> Result<()> {
    let lan = net::iface::detect().await?;
    if !json {
        eprintln!("Listening on {} for {wait} s...", lan.ifname);
    }
    let (capture, list) =
        inventory::scan(&cfg.inventory, &lan, std::time::Duration::from_secs(wait)).await;
    if json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    println!("{:<15}  {:<17}  {:<32}  MAKER", "IP", "MAC", "NAME");
    for d in &list {
        let mac = d.macs.first().map(ToString::to_string).unwrap_or_default();
        let mut name = d.display_name.clone();
        if d.this_computer {
            name.push_str(" (this computer)");
        }
        let maker = match (&d.device.vendor, d.device.random_mac) {
            (Some(v), _) => inventory::short_vendor(v),
            (None, true) => "private address".into(),
            (None, false) => "-".into(),
        };
        println!(
            "{:<15}  {mac:<17}  {:<32}  {maker}",
            d.device.ip.as_deref().unwrap_or("-"),
            truncate(&name, 32)
        );
    }
    println!("\n{} devices.", list.len());
    if capture == inventory::Capture::Limited {
        eprintln!(
            "Only devices this computer talked to recently are listed. For a full sweep run:\n  sudo setcap cap_net_raw+ep {}",
            std::env::current_exe()?.display()
        );
    }
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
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
