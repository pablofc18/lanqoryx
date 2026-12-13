# Exposure audit

The exposure audit shows how reachable the network is from the internet. Code:
[`src/upnp.rs`](../src/upnp.rs) and [`src/upnp/audit.rs`](../src/upnp/audit.rs).

Every `exposure.interval_secs` (5 min, never less than 1 min) it checks three
things.

## Public IP

lanqoryx fetches `exposure.public_ip_url` over IPv4 and reads its `ip=` line.
The default is Cloudflare's `https://www.cloudflare.com/cdn-cgi/trace`. Each
period with the same address is one row in `public_ips`, so the dashboard can
say since when the current address holds and how many it had before. A change
is logged.

## UPnP and opened ports

Many routers let any LAN device open ports to the internet by itself through
UPnP (Internet Gateway Device). lanqoryx finds the router with SSDP (a
3-second multicast search), then asks it over SOAP for its WAN address, its
traffic counters and every port mapping.

Each mapping (protocol, external port, LAN client, internal port) is tracked in
`port_mappings` with when it was first and last seen and when it was removed.
When a new one appears, lanqoryx logs a warning naming the LAN device behind it
and, with ntfy configured, sends a notification.

When no router answers SSDP, UPnP is off or filtered. That is the safer
setting, and the dashboard says so. lanqoryx then looks for the router again
every 30 minutes instead of every check.

## Carrier-grade NAT

With UPnP, lanqoryx compares the router's WAN address with the public IP.
The connection is behind carrier-grade NAT (shared with other customers of the
ISP, so nothing on the internet can connect in) when the WAN address is in
`100.64.0.0/10`, or simply differs from the public IP. Without UPnP this
cannot be told, and the status shows as unknown.

## `lanqoryx ports`

Runs one check and prints the public IP, the UPnP status, the CGNAT verdict
and the open mappings.

## Limits

- IPv4 only.
- Ports forwarded by hand in the router's settings may be missing: many
  routers report only the mappings made through UPnP.
