//! DNS probes: one through the system resolver (what your apps actually use)
//! and one straight to a public resolver, to tell "my DNS setup is broken"
//! from "DNS on the internet is broken".

use std::net::IpAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use hickory_resolver::config::{NameServerConfig, ResolverConfig};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::{Resolver, ResolverBuilder, TokioResolver};

fn tune(mut b: ResolverBuilder<TokioRuntimeProvider>, wait: Duration) -> Result<TokioResolver> {
    let opts = b.options_mut();
    // No cache: every probe must reach the server to measure it.
    opts.cache_size = 0;
    opts.attempts = 1;
    opts.timeout = wait;
    b.build().context("building DNS resolver")
}

pub fn system(wait: Duration) -> Result<TokioResolver> {
    tune(
        Resolver::builder_tokio().context("reading /etc/resolv.conf")?,
        wait,
    )
}

pub fn direct(server: IpAddr, wait: Duration) -> Result<TokioResolver> {
    let cfg = ResolverConfig::from_name_servers(vec![NameServerConfig::udp(server)]);
    tune(
        Resolver::builder_with_config(cfg, TokioRuntimeProvider::default()),
        wait,
    )
}

/// Resolves `domain` and returns the time it took.
pub async fn lookup(resolver: &TokioResolver, domain: &str) -> Result<Duration> {
    let start = Instant::now();
    let answer = resolver.lookup_ip(domain).await?;
    if answer.iter().next().is_none() {
        anyhow::bail!("empty answer");
    }
    Ok(start.elapsed())
}
