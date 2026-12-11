//! Bufferbloat test: latency at rest vs. latency while the link is saturated.
//! A big jump means the router or modem queues too much, which is what makes
//! calls and games lag while someone downloads.
//!
//! Load comes from Cloudflare's public speed test endpoints, and runs only on
//! demand because it uses the whole connection for ~25 seconds.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use bytes::Bytes;
use futures::StreamExt;
use futures::future::join_all;
use serde::Serialize;
use tokio::time::sleep;

use super::icmp;
use crate::store::{BufferbloatRun, now_ms};

/// The endpoint refuses (403) much larger requests, so each stream loops over these.
const DOWN_URL: &str = "https://speed.cloudflare.com/__down?bytes=25000000";
const UP_URL: &str = "https://speed.cloudflare.com/__up";
const STREAMS: usize = 4;
const IDLE: Duration = Duration::from_secs(5);
const LOADED: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_millis(200);
const PING_WAIT: Duration = Duration::from_secs(1);
/// Load ramps up during the first seconds; latency measured then is not representative.
const WARMUP: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle,
    Download,
    Upload,
}

/// Runs the test. `progress` is called as each phase starts.
pub async fn run(target: IpAddr, progress: impl Fn(Phase) + Send + Sync) -> Result<BufferbloatRun> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("lanqoryx/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let mut seq: u16 = 40_000;

    progress(Phase::Idle);
    let idle = pings(target, IDLE, &mut seq, Duration::ZERO).await;

    progress(Phase::Download);
    let (down_rtts, down_bytes) = tokio::join!(
        pings(target, LOADED, &mut seq, WARMUP),
        download(&client, LOADED)
    );
    let down_bytes = down_bytes?;

    progress(Phase::Upload);
    let (up_rtts, up_bytes) = tokio::join!(
        pings(target, LOADED, &mut seq, WARMUP),
        upload(&client, LOADED)
    );

    let (Some(idle_ms), Some(download_ms), Some(upload_ms)) =
        (median(idle), median(down_rtts), median(up_rtts))
    else {
        bail!("{target} did not answer pings; cannot measure latency");
    };
    let secs = LOADED.as_secs_f64();
    let bloat = (download_ms.max(upload_ms) - idle_ms).max(0.0);
    Ok(BufferbloatRun {
        ts: now_ms(),
        idle_ms,
        download_ms,
        upload_ms,
        download_mbps: mbps(down_bytes, secs),
        upload_mbps: mbps(up_bytes, secs),
        grade: grade(bloat).into(),
    })
}

/// Pings every `PING_EVERY` for `span`, ignoring results from the first `skip`.
async fn pings(target: IpAddr, span: Duration, seq: &mut u16, skip: Duration) -> Vec<f64> {
    let start = Instant::now();
    let mut waits = Vec::new();
    while start.elapsed() < span {
        *seq = seq.wrapping_add(1);
        let s = *seq;
        let counted = start.elapsed() >= skip;
        waits.push(tokio::spawn(async move {
            let rtt = icmp::ping(target, s, PING_WAIT).await;
            (counted, rtt)
        }));
        sleep(PING_EVERY).await;
    }
    join_all(waits)
        .await
        .into_iter()
        .filter_map(|r| match r {
            Ok((true, Ok(Some(rtt)))) => Some(rtt.as_secs_f64() * 1000.0),
            _ => None,
        })
        .collect()
}

async fn download(client: &reqwest::Client, span: Duration) -> Result<u64> {
    let total = Arc::new(AtomicU64::new(0));
    let deadline = Instant::now() + span;
    let streams = (0..STREAMS).map(|_| {
        let total = total.clone();
        async move {
            while Instant::now() < deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                let resp = match tokio::time::timeout(left, client.get(DOWN_URL).send()).await {
                    Err(_) => break,
                    Ok(r) => r?.error_for_status()?,
                };
                let mut body = resp.bytes_stream();
                loop {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match tokio::time::timeout(left, body.next()).await {
                        Ok(Some(chunk)) => {
                            total.fetch_add(chunk?.len() as u64, Ordering::Relaxed);
                        }
                        // Body finished: start the next request.
                        Ok(None) => break,
                        // Deadline reached mid-body.
                        Err(_) => return Ok(()),
                    }
                }
            }
            Ok::<_, reqwest::Error>(())
        }
    });
    for r in join_all(streams).await {
        r.map_err(|e| {
            anyhow::anyhow!(
                "download from {}: {e}",
                e.url()
                    .map_or("server", |u| u.host_str().unwrap_or("server"))
            )
        })?;
    }
    Ok(total.load(Ordering::Relaxed))
}

async fn upload(client: &reqwest::Client, span: Duration) -> u64 {
    let total = Arc::new(AtomicU64::new(0));
    let deadline = Instant::now() + span;
    // Incompressible filler so no middlebox can shrink it.
    let chunk = Bytes::from(filler(256 * 1024));
    let streams = (0..STREAMS).map(|_| {
        let total = total.clone();
        let chunk = chunk.clone();
        async move {
            let body = futures::stream::unfold((), move |()| {
                let chunk = chunk.clone();
                let total = total.clone();
                async move {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    total.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                    Some((Ok::<_, std::io::Error>(chunk), ()))
                }
            });
            let req = client.post(UP_URL).body(reqwest::Body::wrap_stream(body));
            // The server may answer or reset after the deadline; either way the bytes went out.
            let _ = tokio::time::timeout(span + Duration::from_secs(5), req.send()).await;
        }
    });
    join_all(streams).await;
    total.load(Ordering::Relaxed)
}

pub fn filler(len: usize) -> Vec<u8> {
    // xorshift64: cheap, deterministic, and not compressible in practice.
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[0]
        })
        .collect()
}

/// Throughput in megabits per second.
#[allow(
    clippy::cast_precision_loss,
    reason = "byte counts stay far below 2^52, where f64 is still exact"
)]
fn mbps(bytes: u64, secs: f64) -> f64 {
    bytes as f64 * 8.0 / secs / 1e6
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    Some(if v.len().is_multiple_of(2) {
        f64::midpoint(v[m - 1], v[m])
    } else {
        v[m]
    })
}

/// Grade by added latency under load, on the scale popularized by the
/// Waveform bufferbloat test.
pub fn grade(added_ms: f64) -> &'static str {
    match added_ms {
        x if x < 5.0 => "A+",
        x if x < 30.0 => "A",
        x if x < 60.0 => "B",
        x if x < 200.0 => "C",
        x if x < 400.0 => "D",
        _ => "F",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grades() {
        assert_eq!(grade(0.0), "A+");
        assert_eq!(grade(12.0), "A");
        assert_eq!(grade(45.0), "B");
        assert_eq!(grade(150.0), "C");
        assert_eq!(grade(399.0), "D");
        assert_eq!(grade(900.0), "F");
    }

    #[test]
    fn medians() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0, 3.0, 2.0]), Some(2.5));
    }

    #[test]
    fn filler_is_not_trivially_repetitive() {
        let f = filler(4096);
        let distinct: std::collections::HashSet<u8> = f.iter().copied().collect();
        assert!(distinct.len() > 200);
    }
}
