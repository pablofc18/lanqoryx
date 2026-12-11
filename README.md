<p align="center">
  <img src="docs/logo.png" alt="lanqoryx" width="420">
</p>

<p align="center">
  <strong>Know where your home network is failing: the cable, the router, your ISP or DNS.</strong>
</p>

<p align="center">
  <a href="https://github.com/pablofc18/lanqoryx/actions/workflows/ci.yml"><img src="https://github.com/pablofc18/lanqoryx/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/rust-2024_edition-orange.svg" alt="Rust 2024 edition">
  <img src="https://img.shields.io/badge/platform-linux-lightgrey.svg" alt="Linux">
</p>

---

**lanqoryx** is a single, self-contained Rust binary that watches your home
network from any Linux machine on it. It probes every hop between you and the
web, records outages, and explains them in plain language, without needing
any access to your router. It works with the locked-down box your ISP gave you.

<p align="center">
  <img src="docs/screenshot.png" alt="lanqoryx dashboard" width="900">
</p>

## Features

- **Hop-by-hop connection monitor.** Every few seconds: ICMP to your router and
  to three public anycast hosts, DNS through your system resolver and directly
  to a public one, and a real HTTPS request.
- **Outage classification.** Each round is reduced to a status that says where
  the fault is:

  | Status | What it means |
  |---|---|
  | `lan_down` | Not even the router answers: cable, switch, WiFi or the router itself |
  | `isp_down` | The router answers, nothing past it does |
  | `dns_down` | The internet answers, but names do not resolve |
  | `degraded` | Everything answers, but slowly, or HTTPS fails |

  Incidents open and close with hysteresis, so a single lost packet never
  counts as an outage and a single good round never ends one.
- **Device inventory.** Who is on your network, with the maker from the IEEE
  registry, names from DHCP and mDNS ("Living Room TV"), what each device
  offers (Chromecast, AirPlay, printer...) and whether it is online. Phones
  and laptops that rotate their private (randomized) MAC address are kept as
  one device. New devices are flagged in the dashboard and can push a
  notification to your phone through [ntfy](https://ntfy.sh).
- **Exposure audit.** Your public IP and its changes, whether your ISP puts
  you behind carrier-grade NAT, and every port that devices opened to the
  internet on your router through UPnP, with the device that opened it. A new
  open port triggers a notification.
- **WiFi survey by room.** Scan a QR code on the dashboard, walk around with
  your phone and test each room from the browser: latency and jitter over a
  WebSocket echo, then download and upload speed against this (wired)
  machine, so the wireless link is what gets measured. Rooms are compared side
  by side to find the weak spots.
- **Bufferbloat test.** Measures latency at rest and while the link is
  saturated by parallel downloads and uploads, then grades the added lag from
  A+ to F. This is what makes video calls stutter while someone downloads.
- **`lanqoryx doctor`.** The same probes as a one-shot terminal diagnosis, with
  a non-zero exit code when something is wrong, for scripts and alerts.
- **Web dashboard.** The live path from your machine to the web, latency and
  packet-loss history, the outage log and the bufferbloat test. Assets, charts
  and fonts are embedded in the binary: no build step, no CDN, no telemetry.
- **Least privilege.** Never needs root. Monitoring uses unprivileged ping
  sockets; full device discovery needs only `CAP_NET_RAW`, and without it
  lanqoryx falls back to the kernel's neighbor table.

## Quick start

```sh
git clone https://github.com/pablofc18/lanqoryx
cd lanqoryx
cargo build --release

./target/release/lanqoryx doctor          # one-shot diagnosis
./target/release/lanqoryx devices         # who is on the network
./target/release/lanqoryx ports           # public IP, CGNAT, ports open through UPnP
./target/release/lanqoryx run             # daemon + dashboard on http://127.0.0.1:7878
```

```text
$ lanqoryx doctor
Interface enp4s0  address 192.168.1.43/24  gateway 192.168.1.1
Probing 5 rounds...

probe                median        max   loss
dns:1.1.1.1         17.4 ms    22.1 ms     0%
dns:system           1.0 ms     1.1 ms     0%
gateway              4.6 ms     7.0 ms     0%
https               17.2 ms    80.5 ms     0%
wan:1.1.1.1         16.3 ms    17.4 ms     0%
wan:8.8.8.8         17.1 ms    18.7 ms     0%
wan:9.9.9.9         17.1 ms    18.7 ms     0%

Verdict: all good. The LAN, your ISP, DNS and HTTPS answer normally.
```

### Requirements

- Linux with ping sockets enabled for your group. Most distributions already
  allow them; if `doctor` reports otherwise:

  ```sh
  sudo sysctl -w net.ipv4.ping_group_range="0 2147483647"
  ```

- For full device discovery, the `CAP_NET_RAW` capability (re-run after
  every build, since rebuilding replaces the binary):

  ```sh
  sudo setcap cap_net_raw+ep target/release/lanqoryx
  ```

- A recent stable Rust toolchain to build.

### Testing WiFi from your phone

The WiFi survey needs the dashboard reachable from your LAN. Set
`listen = "0.0.0.0:7878"` in the config and allow the port from your local
network only, for example with ufw:

```sh
sudo ufw allow from 192.168.1.0/24 to any port 7878 proto tcp
```

The dashboard then shows a QR code that opens the test on your phone. There
is no authentication, so never expose this port beyond your home network.

## Running as a service

[`packaging/lanqoryx.service`](packaging/lanqoryx.service) runs lanqoryx as a
throwaway system user (`DynamicUser`) inside a hardened sandbox, with its data
in `/var/lib/lanqoryx` and its config in `/etc/lanqoryx/config.toml`:

```sh
sudo install -m755 target/release/lanqoryx /usr/local/bin/
sudo install -m644 packaging/lanqoryx.service /etc/systemd/system/
sudo systemctl enable --now lanqoryx
```

## Configuration

Configuration is optional. Copy [`config.example.toml`](config.example.toml)
to `~/.config/lanqoryx/config.toml` and keep only the keys you want to change.
Unknown keys are rejected, so typos fail loudly.

| Key | Default | Purpose |
|---|---|---|
| `listen` | `127.0.0.1:7878` | Dashboard address. Use `0.0.0.0:7878` to open it from your phone |
| `monitor.interval_secs` | `5` | Seconds between probe rounds |
| `monitor.wan_targets` | `1.1.1.1`, `8.8.8.8`, `9.9.9.9` | Internet hosts; the WAN is up while any answers |
| `monitor.open_after` / `close_after` | `3` / `3` | Bad/good rounds in a row to open/close an incident |
| `monitor.wan_degraded_ms` | `150` | Best WAN latency above this counts as degraded |
| `monitor.retention_days` | `14` | Raw samples older than this are pruned |
| `inventory.sweep_interval_secs` | `120` | Seconds between ARP sweeps of the subnet |
| `inventory.presence_timeout_mins` | `15` | Unseen for this long: shown as away |
| `exposure.interval_secs` | `300` | Seconds between public IP and UPnP checks |
| `notify.ntfy_url` | unset | ntfy topic URL for new devices and newly opened ports |

## How it works

```text
                     ┌──────────────── lanqoryx ────────────────┐
  netlink ─────────► │ interface + gateway detection            │
                     │                                          │
  AF_PACKET + BPF ───┤ ARP / DHCP / mDNS ──► device identity    │
                     │                                          │
  ICMP ping sockets ─┤                                          │
  DNS (hickory) ─────┤ probe round ──► classifier ──► incidents │ ──► SQLite (WAL)
  HTTPS (reqwest) ───┤   every 5 s     (hysteresis)             │
                     │                                          │
                     │ axum: JSON API + embedded dashboard      │ ──► browser
                     └──────────────────────────────────────────┘
```

- **ICMP without privileges.** `SOCK_DGRAM` + `IPPROTO_ICMP` sockets. Each
  ping runs on its own task so its reply is timestamped as soon as it arrives,
  not after unrelated DNS or TLS work. Replies are matched by source address
  and sequence number; the kernel owns the echo identifier.
- **Device discovery.** An `AF_PACKET` socket with a hand-written classic BPF
  filter (unit tested with a small BPF interpreter) receives only ARP, DHCP and
  mDNS frames, before the host firewall sees them. ARP requests sweep the
  subnet every two minutes at a gentle 250 packets per second. DHCP options
  12, 55, 60 and 61 give host names and OS fingerprints; mDNS answers give
  friendly names and services. Randomized MACs are merged by DHCP client
  identifier or a distinctive host name
  ([`src/inventory/identity.rs`](src/inventory/identity.rs)).
- **UPnP audit.** A small hand-written IGD client: SSDP discovery (multicast,
  plus unicast to the gateway), the device description, and SOAP calls to
  `GetExternalIPAddress` and `GetGenericPortMappingEntry`, tested end to end
  against a fake router served over HTTP. Routers that do not answer UPnP are
  reported as the safer configuration they are.
- **WiFi survey.** The browser drives the test: 30 WebSocket echoes for
  latency and jitter, then four parallel streams for six seconds each way,
  ignoring the first second while TCP ramps up. Downloads stream
  incompressible data; uploads use `XMLHttpRequest` progress events, the only
  way browsers report upload bytes as they leave.
- **Interface detection.** The IPv4 default route is read over netlink, so
  Docker bridges, veth pairs and VPN links are ignored.
- **Classification** is a pure, unit-tested state machine
  ([`src/monitor/classify.rs`](src/monitor/classify.rs)). A router that ignores
  pings to itself is not reported as down while traffic still gets past it.
- **Storage.** SQLite in WAL mode through `sqlx` with embedded migrations,
  aggregated into time buckets on read.
- **Stack.** `tokio`, `axum`, `sqlx`, `hickory-resolver`/`hickory-proto`,
  `reqwest` (rustls), `rtnetlink`, `etherparse`, and [uPlot](https://github.com/leeoniya/uPlot) for charts.

## Roadmap

- [x] **Connection monitor:** hop-by-hop probes, outage classification, bufferbloat test, dashboard
- [x] **Device inventory:** ARP, DHCP and mDNS discovery, vendor lookup, new-device alerts, randomized-MAC handling
- [x] **Exposure audit:** UPnP port mappings per device, public IP changes, CGNAT detection
- [x] **WiFi survey:** per-room speed and latency tests from your phone's browser, with a QR code to start

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs the same three checks on every push and pull request.

## License

[MIT](LICENSE). Vendored third-party assets keep their own licenses; see
[`web/vendor/README.md`](web/vendor/README.md).
