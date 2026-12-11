//! Finds the LAN interface through the kernel's routing table (netlink), so
//! Docker bridges, VPNs and other virtual links are ignored.

use std::net::{IpAddr, Ipv4Addr};

use anyhow::{Context, Result, bail};
use futures::TryStreamExt;
use rtnetlink::packet_route::address::AddressAttribute;
use rtnetlink::packet_route::link::LinkAttribute;
use rtnetlink::packet_route::route::{RouteAddress, RouteAttribute};
use rtnetlink::{RouteMessageBuilder, new_connection};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct LanInfo {
    pub ifname: String,
    pub ifindex: u32,
    pub gateway: Ipv4Addr,
    pub address: Ipv4Addr,
    pub prefix_len: u8,
    /// Hardware address of the interface, when it has one.
    pub mac: Option<crate::inventory::mac::Mac>,
}

/// Returns the interface, address and gateway of the IPv4 default route.
/// With several default routes, the one with the lowest metric wins.
pub async fn detect() -> Result<LanInfo> {
    let (conn, handle, _) = new_connection().context("opening netlink socket")?;
    tokio::spawn(conn);

    let mut best: Option<(u32, u32, Ipv4Addr)> = None; // (metric, ifindex, gateway)
    let mut routes = handle
        .route()
        .get(RouteMessageBuilder::<Ipv4Addr>::new().build())
        .execute();
    while let Some(route) = routes.try_next().await? {
        if route.header.destination_prefix_length != 0 {
            continue;
        }
        let (mut gw, mut oif, mut metric) = (None, None, 0);
        for attr in &route.attributes {
            match attr {
                RouteAttribute::Gateway(RouteAddress::Inet(ip)) => gw = Some(*ip),
                RouteAttribute::Oif(idx) => oif = Some(*idx),
                RouteAttribute::Priority(m) => metric = *m,
                _ => {}
            }
        }
        if let (Some(gw), Some(oif)) = (gw, oif)
            && best.is_none_or(|(m, _, _)| metric < m)
        {
            best = Some((metric, oif, gw));
        }
    }
    let Some((_, ifindex, gateway)) = best else {
        bail!("no IPv4 default route; is the network up?");
    };

    let (mut ifname, mut mac) = (None, None);
    let mut links = handle.link().get().match_index(ifindex).execute();
    while let Some(link) = links.try_next().await? {
        for attr in link.attributes {
            match attr {
                LinkAttribute::IfName(name) => ifname = Some(name),
                LinkAttribute::Address(addr) => mac = crate::inventory::mac::Mac::from_slice(&addr),
                _ => {}
            }
        }
    }

    let mut addr = None;
    let mut addrs = handle
        .address()
        .get()
        .set_link_index_filter(ifindex)
        .execute();
    while let Some(msg) = addrs.try_next().await? {
        for attr in &msg.attributes {
            if let AddressAttribute::Address(IpAddr::V4(ip)) = attr {
                addr = Some((*ip, msg.header.prefix_len));
            }
        }
    }
    let (address, prefix_len) = addr.context("default interface has no IPv4 address")?;

    Ok(LanInfo {
        ifname: ifname.unwrap_or_else(|| format!("if{ifindex}")),
        ifindex,
        gateway,
        address,
        prefix_len,
        mac,
    })
}
