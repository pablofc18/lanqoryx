# Architecture

lanqoryx is one Rust binary. `lanqoryx run` starts a long-lived daemon; the
other subcommands (`doctor`, `devices`, `ports`) run one check and exit. They
share the same probe, discovery and audit code.

## The daemon

`lanqoryx run` ([`src/main.rs`](../src/main.rs)) does this at startup:

1. Checks that ICMP ping sockets are allowed for the user, and stops with
   instructions if not.
2. Finds the LAN interface, its address and the gateway from the IPv4 default
   route over netlink ([`src/net/iface.rs`](../src/net/iface.rs)). Docker
   bridges and VPN links are ignored. Without a default route the daemon still
   runs, with the gateway probe, inventory and exposure audit off until it is
   restarted.
3. Opens the SQLite database and applies pending migrations.
4. Spawns the background tasks below and serves the dashboard and API.

On Ctrl-C or SIGTERM (what systemd sends) the web server shuts down gracefully
and the tasks are aborted. An incident still open at that point is closed on
the next start.

### Background tasks

| Task | Code | Cadence | What it does |
|---|---|---|---|
| Monitor | [`src/monitor.rs`](../src/monitor.rs) | Every `monitor.interval_secs` (5 s) | Runs a probe round, stores the samples, updates the status and incidents |
| Inventory | [`src/inventory.rs`](../src/inventory.rs) | Continuous, plus sweeps and queries | Collects observations of devices and folds them into the device list |
| Exposure | [`src/upnp/audit.rs`](../src/upnp/audit.rs) | Every `exposure.interval_secs` (5 min) | Checks the public IP and the router's UPnP port mappings |
| Web | [`src/web.rs`](../src/web.rs) | On request | Serves the dashboard, the WiFi test page and the JSON API |

The lag-under-load test runs as a short-lived task started from the dashboard.

### Shared state

Tasks never talk to each other directly. Each one owns a piece of state behind
a `tokio::sync::RwLock`, and the web handlers read it:

- `SharedLive`: the current status, the last round's samples and the LAN info.
- `SharedInventory`: the device list in memory and the capture mode.
- `SharedExposure`: the last exposure check.

Everything that must survive a restart is also written to SQLite. On start the
inventory is loaded back from the database.

## Data flow

```text
  probes ──► classifier ──► incidents ─┐
     │                                 │
     └──────► samples ─────────────────┼──► SQLite ◄── API reads history
                                       │
  ARP / DHCP / mDNS / neighbor table   │
     └──► observations ──► identity ───┤
                                       │
  public IP / UPnP ──► audit ──────────┘
                │
                └──► ntfy notifications (new devices, opened ports)
```

## Source tree

| Path | Purpose |
|---|---|
| `src/main.rs` | Command line, daemon startup and shutdown, `devices` and `ports` output |
| `src/config.rs` | Configuration file and defaults |
| `src/doctor.rs` | `lanqoryx doctor` |
| `src/monitor.rs` | Probe round and monitor loop |
| `src/monitor/classify.rs` | Pure outage classifier with hysteresis |
| `src/monitor/icmp.rs` | Unprivileged ping over Linux ping sockets |
| `src/monitor/dns.rs` | System and direct DNS resolvers |
| `src/monitor/bufferbloat.rs` | Lag-under-load test |
| `src/net/iface.rs` | LAN interface and gateway detection over netlink |
| `src/inventory.rs` | Discovery sources, sweeps, the inventory loop, display names |
| `src/inventory/packet.rs` | ARP, DHCP and mDNS frame parsing |
| `src/inventory/identity.rs` | Device identity and private MAC merging |
| `src/inventory/mac.rs` | MAC addresses and the vendor registry lookup |
| `src/inventory/rawsock.rs` | `AF_PACKET` socket with a classic BPF filter |
| `src/upnp.rs`, `src/upnp/xml.rs` | SSDP discovery and SOAP client for Internet Gateway Devices |
| `src/upnp/audit.rs` | Periodic exposure check |
| `src/wifi.rs` | WiFi survey endpoints |
| `src/notify.rs` | ntfy client |
| `src/store.rs` | SQLite access |
| `src/web.rs` | HTTP routes and API handlers |
| `web/` | Dashboard and WiFi test page, embedded in the binary at build time |
| `migrations/` | SQL migrations, embedded in the binary |
| `data/oui.tsv` | IEEE vendor registry, embedded in the binary |
| `packaging/lanqoryx.service` | systemd unit |

## Design choices

- **One binary, no runtime files.** The dashboard, fonts, chart library,
  migrations and vendor registry are compiled in, so installing is copying one
  file.
- **Least privilege.** Monitoring needs no privileges at all. Only full device
  discovery needs `CAP_NET_RAW`, and lanqoryx degrades gracefully without it.
  See [Deployment](deployment.md).
- **No router access.** Everything is learned from the outside: pings, DNS,
  HTTPS, passive traffic and UPnP, which the router answers to anyone on the
  LAN.
- **Pure core logic.** The classifier, the identity rules and the packet
  parsers have no I/O, so they are unit tested directly.
