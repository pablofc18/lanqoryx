//! Device inventory: who is on the network.
//!
//! Sources, from least to most privileged:
//! - the kernel's neighbor table over netlink (no privileges),
//! - mDNS service queries, whose unicast answers reach a plain UDP socket
//!   when no host firewall drops them,
//! - an `AF_PACKET` socket (`CAP_NET_RAW`) that sweeps the subnet with ARP and
//!   passively reads ARP, DHCP and mDNS traffic.

pub mod identity;
pub mod mac;
pub mod packet;
pub mod rawsock;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures::TryStreamExt;
use hickory_proto::op::{Message, Query};
use hickory_proto::rr::{Name, RecordType};
use rtnetlink::new_connection;
use rtnetlink::packet_route::AddressFamily;
use rtnetlink::packet_route::neighbour::{NeighbourAddress, NeighbourAttribute, NeighbourState};
use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{RwLock, mpsc};

use crate::config::InventoryConfig;
use crate::net::iface::LanInfo;
use crate::notify::Notifier;
use crate::store::{Store, ms, now_ms};
use identity::{Device, Inventory};
use mac::Mac;
use packet::{MDNS_PORT, Observation, Source, is_friendly};
use rawsock::RawSocket;

/// How much of the network lanqoryx can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capture {
    Starting,
    /// ARP sweeps and passive DHCP/mDNS capture.
    Full,
    /// No `CAP_NET_RAW`: neighbor table and mDNS queries only.
    Limited,
    Disabled,
}

pub struct State {
    pub inventory: Inventory,
    pub capture: Capture,
    pub presence_timeout_ms: i64,
    pub own_mac: Option<Mac>,
    pub gateway: Option<Ipv4Addr>,
}

pub type SharedInventory = Arc<RwLock<State>>;

pub fn new_shared(
    inventory: Inventory,
    cfg: &InventoryConfig,
    lan: Option<&LanInfo>,
) -> SharedInventory {
    Arc::new(RwLock::new(State {
        inventory,
        capture: if cfg.enabled {
            Capture::Starting
        } else {
            Capture::Disabled
        },
        presence_timeout_ms: ms(Duration::from_secs(
            cfg.presence_timeout_mins.saturating_mul(60),
        )),
        own_mac: lan.and_then(|l| l.mac),
        gateway: lan.map(|l| l.gateway),
    }))
}

/// A device as the API and CLI present it.
#[derive(Debug, Clone, Serialize)]
pub struct DeviceView {
    #[serde(flatten)]
    pub device: Device,
    pub macs: Vec<Mac>,
    pub online: bool,
    pub this_computer: bool,
    pub router: bool,
    /// Best human name available.
    pub display_name: String,
    /// The host name, unless it is a generated id. The raw one is kept to
    /// recognize a device across private address rotations.
    pub friendly_hostname: Option<String>,
}

impl State {
    pub fn views(&self, now: i64) -> Vec<DeviceView> {
        let mut v: Vec<DeviceView> = self
            .inventory
            .devices
            .values()
            .map(|d| {
                let macs = self.inventory.macs_of(d.id);
                let router = self
                    .gateway
                    .is_some_and(|gw| d.ip.as_deref() == Some(gw.to_string().as_str()));
                DeviceView {
                    online: now - d.last_seen < self.presence_timeout_ms,
                    this_computer: self.own_mac.is_some_and(|m| macs.contains(&m)),
                    router,
                    display_name: if router
                        && d.label.is_none()
                        && d.mdns_name.is_none()
                        && !d.hostname.as_deref().is_some_and(is_friendly)
                    {
                        "Router".into()
                    } else {
                        display_name(d)
                    },
                    friendly_hostname: d.hostname.clone().filter(|h| is_friendly(h)),
                    macs,
                    device: d.clone(),
                }
            })
            .collect();
        v.sort_by_key(|d| {
            (
                d.device
                    .ip
                    .as_deref()
                    .and_then(|ip| ip.parse::<Ipv4Addr>().ok()),
                d.device.id,
            )
        });
        v
    }
}

pub fn display_name(d: &Device) -> String {
    d.label
        .clone()
        .or_else(|| d.mdns_name.clone())
        .or_else(|| d.hostname.clone().filter(|h| is_friendly(h)))
        .or_else(|| {
            d.vendor
                .clone()
                .map(|v| format!("{} device", short_vendor(&v)))
        })
        .unwrap_or_else(|| {
            if d.random_mac {
                "Device with a private address".into()
            } else {
                "Unknown device".into()
            }
        })
}

/// "Apple" from "Apple, Inc.", "Samsung Electronics" from "Samsung Electronics Co.,Ltd".
pub fn short_vendor(v: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "inc",
        "inc.",
        "corporation",
        "corp",
        "corp.",
        "co",
        "co.",
        "ltd",
        "ltd.",
        "llc",
        "gmbh",
    ];
    let cut = v.find([',', '(']).unwrap_or(v.len());
    let mut words: Vec<&str> = v[..cut].split_whitespace().collect();
    while words.len() > 1
        && words
            .last()
            .is_some_and(|w| SUFFIXES.contains(&w.to_ascii_lowercase().as_str()))
    {
        words.pop();
    }
    words.join(" ")
}

/// Grace period after the first start in which discoveries do not notify:
/// everything is "new" the first time lanqoryx looks.
const LEARNING: Duration = Duration::from_secs(600);
/// Wait before notifying, so DHCP and mDNS can fill in a name first.
const NOTIFY_DELAY: Duration = Duration::from_secs(30);
/// `last_seen` alone is persisted at most this often per device.
const SAVE_EVERY_MS: i64 = 60_000;

pub async fn run(
    cfg: InventoryConfig,
    lan: LanInfo,
    store: Store,
    notifier: Notifier,
    shared: SharedInventory,
) {
    if cfg.presence_timeout_mins.saturating_mul(60) < cfg.sweep_interval_secs.saturating_mul(2) {
        tracing::warn!(
            "presence_timeout_mins is shorter than two ARP sweeps; sleeping devices will flicker \
             between online and away"
        );
    }
    let (tx, mut rx) = mpsc::channel::<Observation>(4096);
    start_sources(&cfg, &lan, tx, &shared).await;

    let learning_until = if shared.read().await.inventory.is_empty() {
        tracing::info!(
            "first inventory run: learning for {} min before notifying",
            LEARNING.as_secs() / 60
        );
        now_ms() + ms(LEARNING)
    } else {
        0
    };
    let mut last_saved: HashMap<i64, i64> = HashMap::new();

    while let Some(mut obs) = rx.recv().await {
        let now = now_ms();
        let mut st = shared.write().await;
        if obs.mac.is_none() {
            // A unicast mDNS answer on the UDP socket: no MAC, find it by IP.
            obs.mac = obs.ip.and_then(|ip| find_mac_by_ip(&st.inventory, ip));
        }
        let Some(change) = st.inventory.observe(&obs, now) else {
            continue;
        };
        let device = st.inventory.devices[&change.device_id].clone();
        drop(st);

        let stale = now - last_saved.get(&device.id).copied().unwrap_or(0) >= SAVE_EVERY_MS;
        if change.is_new || change.fields_changed || stale {
            if let Err(e) = store.save_device(&device).await {
                tracing::error!("saving device: {e:#}");
            }
            last_saved.insert(device.id, now);
        }
        if let Some(mac) = change.new_mac {
            if let Err(e) = store.add_device_mac(mac, device.id, now).await {
                tracing::error!("saving MAC: {e:#}");
            }
            if !change.is_new {
                tracing::info!(
                    "{mac} joined device {} ({})",
                    device.id,
                    display_name(&device)
                );
            }
        }
        if change.is_new {
            tracing::info!(
                "new device {}: {} {}",
                device.id,
                obs.mac.map(|m| m.to_string()).unwrap_or_default(),
                device.ip.as_deref().unwrap_or("")
            );
            if now >= learning_until && notifier.enabled() {
                tokio::spawn(notify_new(device.id, shared.clone(), notifier.clone()));
            }
        }
    }
}

async fn notify_new(id: i64, shared: SharedInventory, notifier: Notifier) {
    tokio::time::sleep(NOTIFY_DELAY).await;
    let (name, details) = {
        let st = shared.read().await;
        let Some(d) = st.inventory.devices.get(&id) else {
            return;
        };
        if d.known {
            return;
        }
        let macs = st.inventory.macs_of(id);
        let mut lines = vec![];
        if let Some(v) = &d.vendor {
            lines.push(format!("Maker: {v}"));
        } else if d.random_mac {
            lines.push("Uses a private (randomized) MAC address".to_string());
        }
        if let Some(ip) = &d.ip {
            lines.push(format!("IP: {ip}"));
        }
        if let Some(m) = macs.first() {
            lines.push(format!("MAC: {m}"));
        }
        (display_name(d), lines.join("\n"))
    };
    if let Err(e) = notifier
        .send(&format!("New device: {name}"), &details, "satellite")
        .await
    {
        tracing::warn!("notification failed: {e:#}");
    }
}

fn find_mac_by_ip(inv: &Inventory, ip: Ipv4Addr) -> Option<Mac> {
    let ip = ip.to_string();
    let dev = inv
        .devices
        .values()
        .find(|d| d.ip.as_deref() == Some(ip.as_str()))?;
    inv.macs_of(dev.id).into_iter().next()
}

/// Starts every observation source the current privileges allow.
async fn start_sources(
    cfg: &InventoryConfig,
    lan: &LanInfo,
    tx: mpsc::Sender<Observation>,
    shared: &SharedInventory,
) {
    if let Some(own) = lan.mac {
        let _ = tx
            .send(Observation {
                mac: Some(own),
                ip: Some(lan.address),
                source: Some(Source::Neighbor),
                hostname: hostname(),
                ..Default::default()
            })
            .await;
    }

    let neighbors = tokio::spawn(poll_neighbors(
        lan.ifindex,
        Duration::from_secs(cfg.neighbor_interval_secs.max(5)),
        tx.clone(),
    ));
    drop(neighbors);

    match RawSocket::open(lan.ifindex) {
        Ok(sock) => {
            let sock = Arc::new(sock);
            shared.write().await.capture = Capture::Full;
            tracing::info!("inventory: full capture on {}", lan.ifname);
            tokio::spawn(capture(sock.clone(), tx.clone()));
            if let Some(targets) = sweep_targets(lan, cfg.max_sweep_hosts) {
                tokio::spawn(sweep_loop(
                    sock,
                    lan.clone(),
                    targets,
                    Duration::from_secs(cfg.sweep_interval_secs.max(30)),
                ));
            } else {
                tracing::warn!(
                    "subnet /{} is larger than max_sweep_hosts; ARP sweeps disabled",
                    lan.prefix_len
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            shared.write().await.capture = Capture::Limited;
            tracing::warn!(
                "inventory: no CAP_NET_RAW, using the neighbor table only. For full discovery run \
                 `sudo setcap cap_net_raw+ep {}`",
                std::env::current_exe()
                    .map_or_else(|_| "lanqoryx".into(), |p| p.display().to_string())
            );
        }
        Err(e) => {
            shared.write().await.capture = Capture::Limited;
            tracing::warn!("inventory: packet capture unavailable: {e}");
        }
    }

    tokio::spawn(mdns_loop(
        lan.address,
        Duration::from_secs(cfg.mdns_interval_secs.max(30)),
        tx,
    ));
}

fn hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// One-shot discovery for `lanqoryx devices`: listens for `wait`, using
/// whatever sources the current privileges allow.
pub async fn scan(
    cfg: &InventoryConfig,
    lan: &LanInfo,
    wait: Duration,
) -> (Capture, Vec<DeviceView>) {
    let shared = new_shared(Inventory::default(), cfg, Some(lan));
    let (tx, mut rx) = mpsc::channel::<Observation>(4096);
    start_sources(cfg, lan, tx, &shared).await;
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(Some(mut obs)) = tokio::time::timeout_at(deadline, rx.recv()).await {
        let mut st = shared.write().await;
        if obs.mac.is_none() {
            obs.mac = obs.ip.and_then(|ip| find_mac_by_ip(&st.inventory, ip));
        }
        st.inventory.observe(&obs, now_ms());
    }
    let st = shared.read().await;
    (st.capture, st.views(now_ms()))
}

/* ---------- neighbor table ---------- */

pub async fn read_neighbors(ifindex: u32) -> Result<Vec<Observation>> {
    let (conn, handle, _) = new_connection().context("opening netlink socket")?;
    tokio::spawn(conn);
    let mut out = Vec::new();
    let mut stream = handle
        .neighbours()
        .get()
        .set_address_family(AddressFamily::Inet)
        .execute();
    while let Some(msg) = stream.try_next().await? {
        if msg.header.ifindex != ifindex
            || !matches!(
                msg.header.state,
                NeighbourState::Reachable
                    | NeighbourState::Stale
                    | NeighbourState::Delay
                    | NeighbourState::Probe
                    | NeighbourState::Permanent
            )
        {
            continue;
        }
        let (mut ip, mut mac) = (None, None);
        for attr in &msg.attributes {
            match attr {
                NeighbourAttribute::Destination(NeighbourAddress::Inet(a)) => ip = Some(*a),
                NeighbourAttribute::LinkLayerAddress(b) => mac = Mac::from_slice(b),
                _ => {}
            }
        }
        if let (Some(ip), Some(mac)) = (ip, mac) {
            out.push(Observation {
                mac: Some(mac),
                ip: Some(ip),
                source: Some(Source::Neighbor),
                ..Default::default()
            });
        }
    }
    Ok(out)
}

async fn poll_neighbors(ifindex: u32, every: Duration, tx: mpsc::Sender<Observation>) {
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        match read_neighbors(ifindex).await {
            Ok(list) => {
                for o in list {
                    if tx.send(o).await.is_err() {
                        return;
                    }
                }
            }
            Err(e) => tracing::warn!("reading neighbor table: {e:#}"),
        }
    }
}

/* ---------- packet capture and ARP sweep ---------- */

async fn capture(sock: Arc<RawSocket>, tx: mpsc::Sender<Observation>) {
    let mut buf = vec![0u8; 65536];
    loop {
        match sock.recv(&mut buf).await {
            Ok(n) => {
                if let Some(obs) = packet::parse_frame(&buf[..n])
                    && tx.send(obs).await.is_err()
                {
                    return;
                }
            }
            Err(e) => {
                tracing::error!("packet capture stopped: {e}");
                return;
            }
        }
    }
}

/// Every address of the subnet except the network, broadcast and our own.
/// `None` when the subnet is larger than `max`.
pub fn sweep_targets(lan: &LanInfo, max: u32) -> Option<Vec<Ipv4Addr>> {
    let prefix = u32::from(lan.prefix_len.min(32));
    if prefix >= 31 {
        return Some(vec![]);
    }
    let size = 1u32 << (32 - prefix);
    if size - 2 > max {
        return None;
    }
    let base = u32::from(lan.address) & !(size - 1);
    Some(
        (1..size - 1)
            .map(|i| Ipv4Addr::from(base + i))
            .filter(|ip| *ip != lan.address)
            .collect(),
    )
}

/// An ARP who-has request from us for `target`.
pub fn arp_request(src_mac: Mac, src_ip: Ipv4Addr, target: Ipv4Addr) -> Vec<u8> {
    let mut f = Vec::with_capacity(42);
    f.extend_from_slice(&Mac::BROADCAST.0);
    f.extend_from_slice(&src_mac.0);
    f.extend_from_slice(&0x0806u16.to_be_bytes());
    f.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
    f.extend_from_slice(&src_mac.0);
    f.extend_from_slice(&src_ip.octets());
    f.extend_from_slice(&[0; 6]);
    f.extend_from_slice(&target.octets());
    f
}

pub async fn sweep_once(sock: &RawSocket, lan: &LanInfo, targets: &[Ipv4Addr]) {
    let Some(mac) = lan.mac else { return };
    for ip in targets {
        if let Err(e) = sock.send(&arp_request(mac, lan.address, *ip)).await {
            tracing::warn!("ARP sweep stopped: {e}");
            return;
        }
        // ~250 requests per second: invisible on any home network.
        tokio::time::sleep(Duration::from_millis(4)).await;
    }
}

async fn sweep_loop(sock: Arc<RawSocket>, lan: LanInfo, targets: Vec<Ipv4Addr>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        sweep_once(&sock, &lan, &targets).await;
    }
}

/* ---------- mDNS ---------- */

/// Service types worth asking for on a home network.
const MDNS_SERVICES: &[&str] = &[
    "_services._dns-sd._udp.local.",
    "_airplay._tcp.local.",
    "_raop._tcp.local.",
    "_companion-link._tcp.local.",
    "_googlecast._tcp.local.",
    "_spotify-connect._tcp.local.",
    "_androidtvremote2._tcp.local.",
    "_amzn-wplay._tcp.local.",
    "_sonos._tcp.local.",
    "_hap._tcp.local.",
    "_matter._tcp.local.",
    "_ipp._tcp.local.",
    "_printer._tcp.local.",
    "_scanner._tcp.local.",
    "_smb._tcp.local.",
    "_workstation._tcp.local.",
    "_ssh._tcp.local.",
    "_http._tcp.local.",
    "_device-info._tcp.local.",
];

pub fn mdns_query() -> Vec<u8> {
    let mut m = Message::query();
    for svc in MDNS_SERVICES {
        if let Ok(name) = Name::from_ascii(svc) {
            m.add_query(Query::query(name, RecordType::PTR));
        }
    }
    m.to_vec().unwrap_or_default()
}

pub fn mdns_socket(local: Ipv4Addr) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_nonblocking(true)?;
    s.set_multicast_if_v4(&local)?;
    s.set_multicast_ttl_v4(255)?;
    s.bind(&SocketAddr::from((local, 0)).into())?;
    UdpSocket::from_std(StdUdpSocket::from(s))
}

pub const MDNS_GROUP: SocketAddr = SocketAddr::new(
    std::net::IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)),
    MDNS_PORT,
);

async fn mdns_loop(local: Ipv4Addr, every: Duration, tx: mpsc::Sender<Observation>) {
    let sock = match mdns_socket(local) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("mDNS queries disabled: {e}");
            return;
        }
    };
    let query = mdns_query();
    let mut tick = tokio::time::interval(every);
    let mut buf = vec![0u8; 9000];
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Err(e) = sock.send_to(&query, MDNS_GROUP).await {
                    tracing::warn!("sending mDNS query: {e}");
                }
            }
            r = sock.recv_from(&mut buf) => {
                let Ok((n, SocketAddr::V4(from))) = r else { continue };
                // The UDP socket does not see MACs; the main loop resolves it by IP.
                if let Some(mut obs) = packet::parse_mdns(Mac([0x02, 0, 0, 0, 0, 1]), *from.ip(), &buf[..n]) {
                    obs.mac = None;
                    if tx.send(obs).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lan(addr: [u8; 4], prefix: u8) -> LanInfo {
        LanInfo {
            ifname: "eth0".into(),
            ifindex: 2,
            gateway: Ipv4Addr::new(addr[0], addr[1], addr[2], 1),
            address: Ipv4Addr::from(addr),
            prefix_len: prefix,
            mac: Some(Mac([0x10, 0x20, 0x30, 0x40, 0x50, 0x60])),
        }
    }

    #[test]
    fn sweep_covers_the_subnet_except_us() {
        let t = sweep_targets(&lan([192, 168, 1, 43], 24), 1024).unwrap();
        assert_eq!(t.len(), 253);
        assert_eq!(t.first(), Some(&Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(t.last(), Some(&Ipv4Addr::new(192, 168, 1, 254)));
        assert!(!t.contains(&Ipv4Addr::new(192, 168, 1, 43)));
        assert!(sweep_targets(&lan([10, 0, 0, 5], 16), 1024).is_none());
        assert_eq!(
            sweep_targets(&lan([10, 0, 0, 5], 22), 1024).unwrap().len(),
            1021
        );
    }

    #[test]
    fn arp_request_parses_back() {
        let l = lan([192, 168, 1, 43], 24);
        let f = arp_request(l.mac.unwrap(), l.address, Ipv4Addr::new(192, 168, 1, 7));
        let obs = packet::parse_frame(&f).unwrap();
        assert_eq!(obs.mac, l.mac);
        assert_eq!(obs.ip, Some(l.address));
    }

    #[test]
    fn mdns_query_is_valid_dns() {
        let m = Message::from_vec(&mdns_query()).unwrap();
        assert_eq!(m.queries.len(), MDNS_SERVICES.len());
    }

    #[test]
    fn generated_host_names_are_not_shown() {
        let phone = Device {
            id: 1,
            first_seen: 0,
            last_seen: 0,
            ip: None,
            hostname: Some("76d98970-a226-4d7d-9f52-7829a878c353".into()),
            mdns_name: None,
            services: String::new(),
            vendor: None,
            vendor_class: None,
            dhcp_fingerprint: None,
            client_id: None,
            random_mac: true,
            label: None,
            known: false,
        };
        assert_eq!(display_name(&phone), "Device with a private address");
        let named = Device {
            hostname: Some("Pablos-Pixel".into()),
            ..phone
        };
        assert_eq!(display_name(&named), "Pablos-Pixel");
    }

    #[test]
    fn names() {
        assert_eq!(short_vendor("Apple, Inc."), "Apple");
        assert_eq!(
            short_vendor("Samsung Electronics Co.,Ltd"),
            "Samsung Electronics"
        );
        assert_eq!(short_vendor("ASKEY COMPUTER CORP"), "ASKEY COMPUTER");
        assert_eq!(short_vendor("Espressif Inc."), "Espressif");
        assert_eq!(
            short_vendor("GIGA-BYTE TECHNOLOGY CO.,LTD."),
            "GIGA-BYTE TECHNOLOGY"
        );
    }
}
