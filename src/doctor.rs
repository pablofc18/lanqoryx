//! `lanqoryx doctor`: a one-shot diagnosis for "the internet is slow".

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Result;

use crate::config::Config;
use crate::monitor::classify::{self, Status};
use crate::monitor::{Probes, bufferbloat, icmp};
use crate::net::iface;

const ROUNDS: u16 = 5;

pub async fn run(cfg: &Config, with_bufferbloat: bool) -> Result<Status> {
    icmp::check_permission()?;
    let lan = match iface::detect().await {
        Ok(lan) => {
            println!(
                "Interface {}  address {}/{}  gateway {}",
                lan.ifname, lan.address, lan.prefix_len, lan.gateway
            );
            Some(lan)
        }
        Err(e) => {
            println!("No default route: {e:#}");
            None
        }
    };
    let probes = Probes::new(&cfg.monitor, lan.as_ref().map(|l| l.gateway))?;

    println!("Probing {ROUNDS} rounds...\n");
    let mut per_probe: BTreeMap<String, (Vec<f64>, u32, Option<String>)> = BTreeMap::new();
    let mut statuses = Vec::new();
    for seq in 1..=ROUNDS {
        let r = probes.round(seq).await;
        statuses.push(classify::instant(&r.round, &probes.thresholds));
        for s in r.samples {
            let entry = per_probe.entry(s.probe).or_default();
            match s.rtt_ms {
                Some(ms) => entry.0.push(ms),
                None => {
                    entry.1 += 1;
                    entry.2 = s.error;
                }
            }
        }
        if seq < ROUNDS {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    println!(
        "{:<16} {:>10} {:>10} {:>6}",
        "probe", "median", "max", "loss"
    );
    for (probe, (rtts, failed, err)) in &per_probe {
        let mut sorted = rtts.clone();
        sorted.sort_by(f64::total_cmp);
        let fmt = |v: Option<&f64>| v.map_or("-".to_string(), |ms| format!("{ms:.1} ms"));
        let loss = f64::from(*failed) / f64::from(ROUNDS) * 100.0;
        print!(
            "{probe:<16} {:>10} {:>10} {:>5.0}%",
            fmt(sorted.get(sorted.len() / 2)),
            fmt(sorted.last()),
            loss
        );
        match err {
            Some(e) if *failed > 0 => println!("  ({e})"),
            _ => println!(),
        }
    }

    let verdict = verdict(&statuses);
    println!("\nVerdict: {}", explain(verdict));

    if with_bufferbloat {
        let target = cfg
            .monitor
            .wan_targets
            .first()
            .copied()
            .unwrap_or([1, 1, 1, 1].into());
        println!("\nBufferbloat test (~25 s, uses your whole connection)...");
        let run = bufferbloat::run(target, |p| println!("  {p:?}...")).await?;
        println!(
            "  idle {:.1} ms, download {:.1} ms ({:.0} Mbps), upload {:.1} ms ({:.0} Mbps)",
            run.idle_ms, run.download_ms, run.download_mbps, run.upload_ms, run.upload_mbps
        );
        println!("  Grade: {}", run.grade);
    }
    Ok(verdict)
}

/// The most frequent problem wins if it showed up in at least two rounds.
fn verdict(statuses: &[Status]) -> Status {
    let mut counts: BTreeMap<Status, usize> = BTreeMap::new();
    for s in statuses.iter().filter(|s| **s != Status::Ok) {
        *counts.entry(*s).or_default() += 1;
    }
    counts
        .into_iter()
        .filter(|(_, n)| *n >= 2)
        .max_by_key(|(s, n)| (*n, *s))
        .map_or(Status::Ok, |(s, _)| s)
}

pub fn explain(s: Status) -> &'static str {
    match s {
        Status::Ok => "all good. The LAN, your ISP, DNS and HTTPS answer normally.",
        Status::Degraded => {
            "working but degraded: high latency or HTTPS failures. \
             Check who is using the connection, or run with --bufferbloat."
        }
        Status::DnsDown => {
            "the internet answers but name resolution fails. \
             Your DNS setup (router or system resolver) is the problem, not your ISP."
        }
        Status::IspDown => {
            "your router answers but nothing beyond it does. \
             The problem is on your ISP's side or the router's WAN link."
        }
        Status::LanDown => {
            "not even the router answers. Check the cable, the switch or the router itself."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Status::*;
    use super::*;

    #[test]
    fn verdict_needs_repetition() {
        assert_eq!(verdict(&[Ok, IspDown, Ok, Ok, Ok]), Ok);
        assert_eq!(verdict(&[Ok, IspDown, Ok, IspDown, Ok]), IspDown);
        assert_eq!(
            verdict(&[Degraded, Degraded, LanDown, LanDown, Ok]),
            LanDown
        );
        assert_eq!(
            verdict(&[Degraded, Degraded, Degraded, LanDown, LanDown]),
            Degraded
        );
    }
}
