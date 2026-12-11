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
- **Bufferbloat test.** Measures latency at rest and while the link is
  saturated by parallel downloads and uploads, then grades the added lag from
  A+ to F. This is what makes video calls stutter while someone downloads.
- **`lanqoryx doctor`.** The same probes as a one-shot terminal diagnosis, with
  a non-zero exit code when something is wrong, for scripts and alerts.
- **Web dashboard.** The live path from your machine to the web, latency and
  packet-loss history, the outage log and the bufferbloat test. Assets, charts
  and fonts are embedded in the binary: no build step, no CDN, no telemetry.
- **Unprivileged by design.** Runs as a normal user. ICMP goes through Linux
  ping sockets, never raw sockets or root.

## Quick start

```sh
git clone https://github.com/pablofc18/lanqoryx
cd lanqoryx
cargo build --release

./target/release/lanqoryx doctor          # one-shot diagnosis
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

- A recent stable Rust toolchain to build.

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

## How it works

```text
                     ┌──────────────── lanqoryx ────────────────┐
  netlink ─────────► │ interface + gateway detection            │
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
- **Interface detection.** The IPv4 default route is read over netlink, so
  Docker bridges, veth pairs and VPN links are ignored.
- **Classification** is a pure, unit-tested state machine
  ([`src/monitor/classify.rs`](src/monitor/classify.rs)). A router that ignores
  pings to itself is not reported as down while traffic still gets past it.
- **Storage.** SQLite in WAL mode through `sqlx` with embedded migrations,
  aggregated into time buckets on read.
- **Stack.** `tokio`, `axum`, `sqlx`, `hickory-resolver`, `reqwest` (rustls),
  `rtnetlink`, and [uPlot](https://github.com/leeoniya/uPlot) for charts.

## Roadmap

- [x] **Connection monitor:** hop-by-hop probes, outage classification, bufferbloat test, dashboard
- [ ] **Device inventory:** who is on the network (ARP, DHCP, mDNS), vendor lookup, alerts for new devices, randomized-MAC handling
- [ ] **UPnP audit:** which devices opened ports to the internet on your router, public IP changes, CGNAT detection
- [ ] **WiFi survey:** per-room speed and latency tests from your phone's browser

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
