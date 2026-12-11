use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

/// Runtime configuration. Every field has a sensible default, so the config
/// file is optional and may contain only the keys you want to override.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address the web UI and API listen on.
    pub listen: SocketAddr,
    /// `SQLite` database path. Defaults to the XDG data dir.
    pub database: Option<PathBuf>,
    pub monitor: MonitorConfig,
    pub inventory: InventoryConfig,
    pub exposure: ExposureConfig,
    pub notify: NotifyConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExposureConfig {
    pub enabled: bool,
    /// Seconds between checks of the public IP and the router's port mappings.
    pub interval_secs: u64,
    /// Plain-text endpoint with an `ip=` line, queried over IPv4.
    pub public_ip_url: String,
}

impl Default for ExposureConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 300,
            public_ip_url: "https://www.cloudflare.com/cdn-cgi/trace".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InventoryConfig {
    pub enabled: bool,
    /// Seconds between ARP sweeps of the subnet (needs `CAP_NET_RAW`).
    pub sweep_interval_secs: u64,
    /// Seconds between mDNS service queries.
    pub mdns_interval_secs: u64,
    /// Seconds between reads of the kernel's neighbor table.
    pub neighbor_interval_secs: u64,
    /// A device unseen for this many minutes is shown as away.
    pub presence_timeout_mins: u64,
    /// Larger subnets are not swept, to stay polite on big networks.
    pub max_sweep_hosts: u32,
}

impl Default for InventoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sweep_interval_secs: 600,
            mdns_interval_secs: 300,
            neighbor_interval_secs: 30,
            presence_timeout_mins: 30,
            max_sweep_hosts: 1024,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyConfig {
    /// ntfy topic URL, e.g. "<https://ntfy.sh/my-secret-topic>". Unset disables notifications.
    pub ntfy_url: Option<String>,
    /// Optional ntfy access token for protected topics.
    pub ntfy_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MonitorConfig {
    /// Seconds between probe rounds.
    pub interval_secs: u64,
    /// Per-probe timeout in milliseconds.
    pub timeout_ms: u64,
    /// Gateway to ping. Detected from the default route when unset.
    pub gateway: Option<Ipv4Addr>,
    /// Internet hosts to ping. The WAN is up while any of them answers.
    pub wan_targets: Vec<IpAddr>,
    /// Domain resolved by the DNS probes.
    pub dns_domain: String,
    /// Public resolver queried directly, bypassing the system resolver.
    pub dns_direct: IpAddr,
    /// URL fetched by the HTTPS probe.
    pub http_url: String,
    /// Consecutive bad rounds needed to open an incident.
    pub open_after: u32,
    /// Consecutive good rounds needed to close an incident.
    pub close_after: u32,
    /// Gateway RTT above this (ms) counts as degraded. Routers answer pings to
    /// themselves slowly (their CPU, not the LAN), so keep this generous.
    pub lan_degraded_ms: f64,
    /// Best WAN RTT above this (ms) counts as degraded.
    pub wan_degraded_ms: f64,
    /// Raw samples older than this are deleted.
    pub retention_days: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 7878)),
            database: None,
            monitor: MonitorConfig::default(),
            inventory: InventoryConfig::default(),
            exposure: ExposureConfig::default(),
            notify: NotifyConfig::default(),
        }
    }
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            interval_secs: 5,
            timeout_ms: 1500,
            gateway: None,
            wan_targets: vec![
                IpAddr::from([1, 1, 1, 1]),
                IpAddr::from([8, 8, 8, 8]),
                IpAddr::from([9, 9, 9, 9]),
            ],
            dns_domain: "example.com".into(),
            dns_direct: IpAddr::from([1, 1, 1, 1]),
            http_url: "https://www.cloudflare.com/cdn-cgi/trace".into(),
            open_after: 3,
            close_after: 3,
            lan_degraded_ms: 50.0,
            wan_degraded_ms: 150.0,
            retention_days: 14,
        }
    }
}

impl Config {
    /// Loads the config from `path`, or from the default location. A missing
    /// default file is fine; a missing explicit file is an error.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let (path, explicit) = match path {
            Some(p) => (p.to_path_buf(), true),
            None => match dirs::config_dir() {
                Some(dir) => (dir.join("lanqoryx/config.toml"), false),
                None => return Ok(Self::default()),
            },
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn database_path(&self) -> Result<PathBuf> {
        if let Some(p) = &self.database {
            return Ok(p.clone());
        }
        let dir = dirs::data_dir()
            .context("no XDG data dir; set `database` in the config")?
            .join("lanqoryx");
        Ok(dir.join("lanqoryx.db"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_file_keeps_defaults() {
        let cfg: Config = toml::from_str("[monitor]\ninterval_secs = 10\n").unwrap();
        assert_eq!(cfg.monitor.interval_secs, 10);
        assert_eq!(cfg.monitor.open_after, 3);
        assert_eq!(cfg.listen.port(), 7878);
    }

    #[test]
    fn example_config_parses_and_matches_defaults() {
        let cfg: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
        let def = Config::default();
        assert_eq!(cfg.listen, def.listen);
        assert_eq!(cfg.monitor.wan_targets, def.monitor.wan_targets);
        assert_eq!(
            cfg.monitor.lan_degraded_ms.to_bits(),
            def.monitor.lan_degraded_ms.to_bits()
        );
        assert_eq!(cfg.monitor.http_url, def.monitor.http_url);
        assert_eq!(
            cfg.inventory.sweep_interval_secs,
            def.inventory.sweep_interval_secs
        );
        assert_eq!(
            cfg.inventory.presence_timeout_mins,
            def.inventory.presence_timeout_mins
        );
        assert!(cfg.notify.ntfy_url.is_none());
        assert_eq!(cfg.exposure.interval_secs, def.exposure.interval_secs);
        assert_eq!(cfg.exposure.public_ip_url, def.exposure.public_ip_url);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<Config>("[monitor]\nintervl = 1\n").is_err());
    }
}
