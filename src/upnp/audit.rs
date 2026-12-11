//! Periodic exposure check: the public IP, whether the ISP puts us behind
//! carrier-grade NAT, and which ports LAN devices opened on the router.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tokio::sync::RwLock;

use super::{
    Gateway, PortMapping, describe, discover, external_ip, is_cgnat, port_mappings, wan_bytes,
};
use crate::config::ExposureConfig;
use crate::inventory::SharedInventory;
use crate::net::iface::LanInfo;
use crate::notify::Notifier;
use crate::store::{PublicIp, Store, StoredMapping, now_ms};

/// Look for the gateway again this often while it does not answer.
const REDISCOVER_MS: i64 = 30 * 60_000;
const SSDP_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpnpState {
    NotChecked,
    /// No gateway answered SSDP: `UPnP` is off, or filtered.
    Unavailable,
    Available,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct MappingView {
    #[serde(flatten)]
    pub mapping: StoredMapping,
    /// Name of the LAN device behind `internal_client`, when known.
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Exposure {
    /// False when exposure checks are turned off in the configuration.
    pub enabled: bool,
    pub checked_at: Option<i64>,
    pub public_ip: Option<Ipv4Addr>,
    pub public_ip_error: Option<String>,
    pub upnp: UpnpState,
    pub upnp_error: Option<String>,
    pub gateway_name: Option<String>,
    /// WAN address the router reports through `UPnP`.
    pub router_wan_ip: Option<Ipv4Addr>,
    /// `None` when it cannot be told (no `UPnP`).
    pub cgnat: Option<bool>,
    /// Bytes (received, sent) through the router's WAN since it booted.
    pub wan_bytes: Option<(u64, u64)>,
    pub mappings: Vec<MappingView>,
    pub public_ip_history: Vec<PublicIp>,
}

pub type SharedExposure = Arc<RwLock<Exposure>>;

pub fn new_shared(enabled: bool) -> SharedExposure {
    Arc::new(RwLock::new(Exposure {
        enabled,
        checked_at: None,
        public_ip: None,
        public_ip_error: None,
        upnp: UpnpState::NotChecked,
        upnp_error: None,
        gateway_name: None,
        router_wan_ip: None,
        cgnat: None,
        wan_bytes: None,
        mappings: Vec::new(),
        public_ip_history: Vec::new(),
    }))
}

/// What one check found, before it is stored.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub public_ip: Option<Ipv4Addr>,
    pub public_ip_error: Option<String>,
    pub upnp: Option<UpnpSnapshot>,
    pub upnp_error: Option<String>,
}

#[derive(Debug)]
pub struct UpnpSnapshot {
    pub gateway_name: Option<String>,
    pub wan_ip: Option<Ipv4Addr>,
    /// Bytes (received, sent) through the WAN since the router booted.
    pub wan_bytes: Option<(u64, u64)>,
    pub mappings: Vec<PortMapping>,
}

pub struct Checker {
    http: reqwest::Client,
    /// Forced onto IPv4: the public IPv4 is what NAT and port mappings concern.
    http_v4: reqwest::Client,
    public_ip_url: String,
    lan: LanInfo,
    gateway: Option<Gateway>,
    last_discovery: i64,
}

impl Checker {
    pub fn new(cfg: &ExposureConfig, lan: LanInfo) -> Result<Self> {
        let ua = concat!("lanqoryx/", env!("CARGO_PKG_VERSION"));
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .user_agent(ua)
                .build()?,
            http_v4: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .user_agent(ua)
                .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
                .build()?,
            public_ip_url: cfg.public_ip_url.clone(),
            lan,
            gateway: None,
            last_discovery: i64::MIN / 2,
        })
    }

    pub async fn check(&mut self) -> Snapshot {
        let mut snap = Snapshot::default();
        match self.public_ip().await {
            Ok(ip) => snap.public_ip = Some(ip),
            Err(e) => snap.public_ip_error = Some(format!("{e:#}")),
        }

        let now = now_ms();
        if self.gateway.is_none() && now - self.last_discovery >= REDISCOVER_MS {
            self.last_discovery = now;
            match discover(self.lan.address, self.lan.gateway, SSDP_WAIT).await {
                Ok(Some(loc)) => match describe(&self.http, loc).await {
                    Ok(gw) => self.gateway = Some(gw),
                    Err(e) => {
                        snap.upnp_error = Some(format!("reading the gateway description: {e:#}"));
                    }
                },
                Ok(None) => {}
                Err(e) => snap.upnp_error = Some(format!("SSDP discovery: {e:#}")),
            }
        }

        if let Some(gw) = &self.gateway {
            match query_gateway(&self.http, gw).await {
                Ok(u) => snap.upnp = Some(u),
                Err(e) => {
                    snap.upnp_error = Some(format!("{e:#}"));
                    // Forget it; the next round rediscovers (the router may have rebooted).
                    self.gateway = None;
                    self.last_discovery = i64::MIN / 2;
                }
            }
        }
        snap
    }

    async fn public_ip(&self) -> Result<Ipv4Addr> {
        let body = self
            .http_v4
            .get(&self.public_ip_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        parse_trace_ip(&body).context("no IPv4 `ip=` line in the answer")
    }
}

async fn query_gateway(http: &reqwest::Client, gw: &Gateway) -> Result<UpnpSnapshot> {
    Ok(UpnpSnapshot {
        gateway_name: gw.friendly_name.clone().or_else(|| gw.model.clone()),
        wan_ip: external_ip(http, gw).await.ok().flatten(),
        wan_bytes: wan_bytes(http, gw).await,
        mappings: port_mappings(http, gw).await?,
    })
}

/// The `ip=` line of a Cloudflare-style trace, if it is an IPv4 address.
pub fn parse_trace_ip(body: &str) -> Option<Ipv4Addr> {
    body.lines()
        .find_map(|l| l.strip_prefix("ip="))
        .and_then(|ip| ip.trim().parse().ok())
}

/// Behind carrier-grade NAT when the router's WAN address is in the shared
/// range, or simply is not the address the internet sees.
pub fn cgnat(router_wan: Option<Ipv4Addr>, public: Option<Ipv4Addr>) -> Option<bool> {
    let wan = router_wan?;
    if is_cgnat(wan) {
        return Some(true);
    }
    public.map(|p| p != wan)
}

type Key = (String, u16, String, u16);

fn key(protocol: &str, ext: u16, client: &str, int: u16) -> Key {
    (protocol.to_string(), ext, client.to_string(), int)
}

/// Mappings that appeared and stored ids that disappeared.
pub fn diff(
    open: &[StoredMapping],
    current: &[PortMapping],
) -> (Vec<PortMapping>, Vec<(i64, PortMapping)>, Vec<i64>) {
    let stored: HashMap<Key, i64> = open
        .iter()
        .map(|m| {
            (
                key(
                    &m.protocol,
                    m.external_port,
                    &m.internal_client,
                    m.internal_port,
                ),
                m.id,
            )
        })
        .collect();
    let mut seen = Vec::new();
    let mut added = Vec::new();
    let mut kept = Vec::new();
    for m in current {
        match stored.get(&key(
            &m.protocol,
            m.external_port,
            &m.internal_client,
            m.internal_port,
        )) {
            Some(id) => {
                seen.push(*id);
                kept.push((*id, m.clone()));
            }
            None => added.push(m.clone()),
        }
    }
    let removed = open
        .iter()
        .map(|m| m.id)
        .filter(|id| !seen.contains(id))
        .collect();
    (added, kept, removed)
}

pub async fn run(
    cfg: ExposureConfig,
    lan: LanInfo,
    store: Store,
    notifier: Notifier,
    shared: SharedExposure,
    inventory: SharedInventory,
) {
    let mut checker = match Checker::new(&cfg, lan) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("exposure checks disabled: {e:#}");
            return;
        }
    };
    let mut tick = tokio::time::interval(Duration::from_secs(cfg.interval_secs.max(60)));
    loop {
        tick.tick().await;
        let snap = checker.check().await;
        if let Err(e) = apply(&snap, &store, &notifier, &shared, &inventory).await {
            tracing::error!("storing exposure check: {e:#}");
        }
    }
}

async fn apply(
    snap: &Snapshot,
    store: &Store,
    notifier: &Notifier,
    shared: &SharedExposure,
    inventory: &SharedInventory,
) -> Result<()> {
    let now = now_ms();
    if let Some(ip) = snap.public_ip
        && store.record_public_ip(&ip.to_string(), now).await?
    {
        tracing::info!("public IP changed to {ip}");
    }

    if let Some(u) = &snap.upnp {
        let open = store.open_port_mappings().await?;
        let (added, kept, removed) = diff(&open, &u.mappings);
        for (id, m) in &kept {
            store.touch_port_mapping(*id, m, now).await?;
        }
        for id in removed {
            store.close_port_mapping(id, now).await?;
        }
        for m in &added {
            store.insert_port_mapping(m, now).await?;
            let who = device_name(inventory, &m.internal_client).await;
            let by = who.map_or_else(
                || m.internal_client.clone(),
                |n| format!("{n} ({})", m.internal_client),
            );
            tracing::warn!(
                "port {}/{} opened to the internet by {by}",
                m.external_port,
                m.protocol
            );
            let body = format!(
                "Opened by {by} through UPnP, forwarding to port {}.{}",
                m.internal_port,
                if m.description.is_empty() {
                    String::new()
                } else {
                    format!(" Description: {}", m.description)
                }
            );
            let title = format!(
                "Port {}/{} opened to the internet",
                m.external_port, m.protocol
            );
            if let Err(e) = notifier.send(&title, &body, "warning").await {
                tracing::warn!("notification failed: {e:#}");
            }
        }
    }

    let mut mappings = Vec::new();
    if snap.upnp.is_some() {
        for m in store.open_port_mappings().await? {
            let device_name = device_name(inventory, &m.internal_client).await;
            mappings.push(MappingView {
                mapping: m,
                device_name,
            });
        }
    }
    let history = store.public_ips(10).await?;

    let mut ex = shared.write().await;
    ex.checked_at = Some(now);
    ex.public_ip = snap.public_ip.or(ex.public_ip);
    ex.public_ip_error.clone_from(&snap.public_ip_error);
    ex.upnp = match (&snap.upnp, &snap.upnp_error) {
        (Some(_), _) => UpnpState::Available,
        (None, Some(_)) => UpnpState::Error,
        (None, None) => UpnpState::Unavailable,
    };
    ex.upnp_error.clone_from(&snap.upnp_error);
    ex.gateway_name = snap.upnp.as_ref().and_then(|u| u.gateway_name.clone());
    ex.router_wan_ip = snap.upnp.as_ref().and_then(|u| u.wan_ip);
    ex.cgnat = cgnat(ex.router_wan_ip, ex.public_ip);
    ex.wan_bytes = snap.upnp.as_ref().and_then(|u| u.wan_bytes);
    ex.mappings = mappings;
    ex.public_ip_history = history;
    Ok(())
}

async fn device_name(inventory: &SharedInventory, ip: &str) -> Option<String> {
    let st = inventory.read().await;
    st.inventory
        .devices
        .values()
        .find(|d| d.ip.as_deref() == Some(ip))
        .map(crate::inventory::display_name)
}

/// One-shot check for `lanqoryx ports`.
pub async fn check_once(cfg: &ExposureConfig, lan: LanInfo) -> Result<(Snapshot, Option<bool>)> {
    let mut c = Checker::new(cfg, lan)?;
    let snap = c.check().await;
    if snap.public_ip.is_none() && snap.upnp.is_none() && snap.upnp_error.is_some() {
        bail!("{}", snap.upnp_error.clone().unwrap_or_default());
    }
    let cg = cgnat(snap.upnp.as_ref().and_then(|u| u.wan_ip), snap.public_ip);
    Ok((snap, cg))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pm(proto: &str, ext: u16, client: &str) -> PortMapping {
        PortMapping {
            protocol: proto.into(),
            external_port: ext,
            internal_client: client.into(),
            internal_port: ext,
            description: String::new(),
            enabled: true,
            lease_secs: 0,
            remote_host: String::new(),
        }
    }

    fn stored(id: i64, m: &PortMapping) -> StoredMapping {
        StoredMapping {
            id,
            protocol: m.protocol.clone(),
            external_port: m.external_port,
            internal_client: m.internal_client.clone(),
            internal_port: m.internal_port,
            description: m.description.clone(),
            enabled: m.enabled,
            lease_secs: m.lease_secs,
            remote_host: m.remote_host.clone(),
            first_seen: 0,
            last_seen: 0,
            removed_at: None,
        }
    }

    #[test]
    fn diff_detects_added_kept_and_removed() {
        let xbox = pm("UDP", 3074, "192.168.1.50");
        let nas = pm("TCP", 443, "192.168.1.10");
        let open = vec![stored(1, &xbox), stored(2, &nas)];
        let moved = pm("TCP", 443, "192.168.1.11"); // same port, different device
        let (added, kept, removed) = diff(&open, &[xbox.clone(), moved.clone()]);
        assert_eq!(added, vec![moved]);
        assert_eq!(kept, vec![(1, xbox)]);
        assert_eq!(removed, vec![2]);
    }

    #[test]
    fn trace_ip() {
        let body = "fl=1\nh=www.cloudflare.com\nip=83.40.1.2\nts=1\n";
        assert_eq!(parse_trace_ip(body), Some(Ipv4Addr::new(83, 40, 1, 2)));
        assert_eq!(parse_trace_ip("ip=2a02::1\n"), None);
        assert_eq!(parse_trace_ip("nothing"), None);
    }

    #[test]
    fn cgnat_detection() {
        let ip = |s: &str| Some(s.parse::<Ipv4Addr>().unwrap());
        assert_eq!(cgnat(None, ip("83.40.1.2")), None);
        assert_eq!(cgnat(ip("100.70.1.2"), None), Some(true));
        assert_eq!(cgnat(ip("83.40.1.2"), ip("83.40.1.2")), Some(false));
        assert_eq!(cgnat(ip("10.0.0.2"), ip("83.40.1.2")), Some(true));
    }
}
