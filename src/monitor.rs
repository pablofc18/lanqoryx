//! Connection monitor: probes the gateway, the internet, DNS and HTTPS every
//! few seconds, stores the samples and turns them into incidents.

pub mod bufferbloat;
pub mod classify;
pub mod dns;
pub mod icmp;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::future::join_all;
use hickory_resolver::TokioResolver;
use serde::Serialize;
use tokio::sync::RwLock;
use tokio::time::{MissedTickBehavior, interval};

use crate::config::MonitorConfig;
use crate::net::iface::LanInfo;
use crate::store::{Sample, Store, ms, now_ms};
use classify::{Classifier, Round, Status, Thresholds};

pub struct Probes {
    gateway: Option<Ipv4Addr>,
    wan: Vec<IpAddr>,
    dns_system: TokioResolver,
    dns_direct: TokioResolver,
    dns_direct_ip: IpAddr,
    domain: String,
    http: reqwest::Client,
    http_url: String,
    wait: Duration,
    pub thresholds: Thresholds,
}

/// What one round measured, ready for display.
#[derive(Debug, Clone)]
pub struct RoundResult {
    pub samples: Vec<Sample>,
    pub round: Round,
}

impl Probes {
    pub fn new(cfg: &MonitorConfig, gateway: Option<Ipv4Addr>) -> Result<Self> {
        let wait = Duration::from_millis(cfg.timeout_ms);
        Ok(Self {
            gateway: cfg.gateway.or(gateway),
            wan: cfg.wan_targets.clone(),
            dns_system: dns::system(wait)?,
            dns_direct: dns::direct(cfg.dns_direct, wait)?,
            dns_direct_ip: cfg.dns_direct,
            domain: cfg.dns_domain.clone(),
            http: reqwest::Client::builder()
                .timeout(wait * 2)
                .user_agent(concat!("lanqoryx/", env!("CARGO_PKG_VERSION")))
                .build()?,
            http_url: cfg.http_url.clone(),
            wait,
            thresholds: Thresholds {
                lan_degraded_ms: cfg.lan_degraded_ms,
                wan_degraded_ms: cfg.wan_degraded_ms,
            },
        })
    }

    /// Runs every probe once, concurrently.
    pub async fn round(&self, seq: u16) -> RoundResult {
        let ts = now_ms();
        let ping = |probe: String, ip: IpAddr| {
            // Each ping gets its own task: if it shared one with the DNS and
            // TLS work, its reply would wait for that work before being timed.
            let task = tokio::spawn(icmp::ping(ip, seq, self.wait));
            async move {
                match task.await {
                    Ok(Ok(Some(rtt))) => sample(ts, probe, Ok(rtt)),
                    Ok(Ok(None)) => sample(ts, probe, Err("timeout".into())),
                    Ok(Err(e)) => sample(ts, probe, Err(e.to_string())),
                    Err(e) => sample(ts, probe, Err(e.to_string())),
                }
            }
        };
        let gateway = async {
            match self.gateway {
                Some(gw) => Some(ping("gateway".into(), IpAddr::V4(gw)).await),
                None => None,
            }
        };
        let wan = join_all(self.wan.iter().map(|ip| ping(format!("wan:{ip}"), *ip)));
        let dns_sys = async {
            let r = dns::lookup(&self.dns_system, &self.domain).await;
            sample(ts, "dns:system".into(), r.map_err(|e| e.to_string()))
        };
        let dns_dir = async {
            let r = dns::lookup(&self.dns_direct, &self.domain).await;
            sample(
                ts,
                format!("dns:{}", self.dns_direct_ip),
                r.map_err(|e| e.to_string()),
            )
        };
        let http = async {
            let start = Instant::now();
            let r = match self.http.get(&self.http_url).send().await {
                Ok(resp) if resp.status().is_success() => Ok(start.elapsed()),
                Ok(resp) => Err(format!("HTTP {}", resp.status())),
                Err(e) => Err(e.without_url().to_string()),
            };
            sample(ts, "https".into(), r)
        };

        let (gateway, wan, dns_sys, dns_dir, http) =
            tokio::join!(gateway, wan, dns_sys, dns_dir, http);

        let round = Round {
            gateway_rtt_ms: gateway.as_ref().and_then(|s| s.rtt_ms),
            wan_rtt_ms: wan.iter().filter_map(|s| s.rtt_ms).reduce(f64::min),
            // The system resolver is what apps use; the direct one only helps explain failures.
            dns_ok: dns_sys.ok,
            http_ok: http.ok,
        };
        let mut samples: Vec<Sample> = gateway.into_iter().collect();
        samples.extend(wan);
        samples.extend([dns_sys, dns_dir, http]);
        RoundResult { samples, round }
    }
}

fn sample(ts: i64, probe: String, r: std::result::Result<Duration, String>) -> Sample {
    match r {
        Ok(rtt) => Sample {
            ts,
            probe,
            ok: true,
            rtt_ms: Some(rtt.as_secs_f64() * 1000.0),
            error: None,
        },
        Err(e) => Sample {
            ts,
            probe,
            ok: false,
            rtt_ms: None,
            error: Some(e),
        },
    }
}

/// Human summary of a round, stored with incidents.
pub fn describe(r: &RoundResult) -> String {
    r.samples
        .iter()
        .map(|s| match (s.rtt_ms, &s.error) {
            (Some(ms), _) => format!("{} {ms:.1} ms", s.probe),
            (None, Some(e)) => format!("{} failed ({e})", s.probe),
            (None, None) => format!("{} failed", s.probe),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Shared state the web API reads.
#[derive(Debug, Clone, Serialize)]
pub struct Live {
    pub lan: Option<LanInfo>,
    pub status: Status,
    pub instant: Status,
    pub since: Option<i64>,
    pub last_round: Option<i64>,
    pub last_samples: Vec<Sample>,
    pub interval_secs: u64,
    pub thresholds: Thresholds,
}

pub type SharedLive = Arc<RwLock<Live>>;

pub fn new_live(lan: Option<LanInfo>, interval_secs: u64, thresholds: Thresholds) -> SharedLive {
    Arc::new(RwLock::new(Live {
        lan,
        status: Status::Ok,
        instant: Status::Ok,
        since: None,
        last_round: None,
        last_samples: Vec::new(),
        interval_secs,
        thresholds,
    }))
}

/// The monitor loop. Runs until the task is dropped.
pub async fn run(cfg: MonitorConfig, probes: Probes, store: Store, live: SharedLive) {
    let period = Duration::from_secs(cfg.interval_secs.max(1));
    let mut ticker = interval(period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut classifier = Classifier::new(cfg.open_after, cfg.close_after);
    let mut open: Option<i64> = None;
    let mut seq: u16 = 0;
    let mut last_prune = Instant::now()
        .checked_sub(Duration::from_secs(3600))
        .unwrap();
    let retention_ms = i64::from(cfg.retention_days) * 86_400_000;

    match store.close_dangling_incidents().await {
        Ok(0) => {}
        Ok(n) => tracing::info!("closed {n} incident(s) left open by a previous run"),
        Err(e) => tracing::warn!("closing dangling incidents: {e:#}"),
    }

    // Unrecorded warm-up: the first round pays for ARP, the TLS handshake and
    // cold caches, which would show up as a fake latency spike.
    probes.round(0).await;

    loop {
        ticker.tick().await;
        seq = seq.wrapping_add(1);
        let result = probes.round(seq).await;
        let ts = result.samples.first().map_or_else(now_ms, |s| s.ts);
        if let Err(e) = store.insert_samples(&result.samples).await {
            tracing::error!("storing samples: {e:#}");
        }

        let inst = classify::instant(&result.round, &probes.thresholds);
        if let Some(t) = classifier.push(inst) {
            tracing::info!("status {} -> {}", t.from.as_str(), t.to.as_str());
            if let Some(id) = open.take()
                && let Err(e) = store.close_incident(id, ts).await
            {
                tracing::error!("closing incident: {e:#}");
            }
            if t.to != Status::Ok {
                // The problem started when the first bad round of the streak ran.
                let started = ts - (i64::from(cfg.open_after) - 1) * ms(period);
                match store
                    .open_incident(t.to.as_str(), started, &describe(&result))
                    .await
                {
                    Ok(id) => open = Some(id),
                    Err(e) => tracing::error!("opening incident: {e:#}"),
                }
            }
            live.write().await.since = Some(ts);
        }

        {
            let mut l = live.write().await;
            l.status = classifier.confirmed();
            l.instant = inst;
            l.last_round = Some(ts);
            l.last_samples = result.samples;
            l.since.get_or_insert(ts);
        }

        if last_prune.elapsed() >= Duration::from_secs(3600) {
            last_prune = Instant::now();
            match store.prune_samples(now_ms() - retention_ms).await {
                Ok(0) => {}
                Ok(n) => tracing::debug!("pruned {n} old samples"),
                Err(e) => tracing::warn!("pruning samples: {e:#}"),
            }
        }
    }
}
