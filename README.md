<p align="center">
  <img src=".github/assets/logo.png" alt="lanqoryx" width="420">
</p>

<p align="center">
  <strong>Know where your home network is failing: the cable, the router, your ISP or DNS.</strong>
</p>

<p align="center">
  <a href="https://github.com/pablofc18/lanqoryx/actions/workflows/ci.yml"><img src="https://github.com/pablofc18/lanqoryx/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/rust-1.94%2B-orange.svg" alt="Rust 1.94+">
  <img src="https://img.shields.io/badge/platform-linux-lightgrey.svg" alt="Linux">
</p>

lanqoryx is a small daemon for any Linux machine on your home network. It
watches the path from your network to the internet, tells you in plain words
where a problem is, keeps track of the devices on your network and what they
expose, and needs no access to your router.

<p align="center">
  <img src=".github/assets/screenshot.png" alt="lanqoryx dashboard" width="900">
</p>

## Features

- **Connection monitor.** Probes the router, the internet, DNS and HTTPS every
  few seconds and classifies every outage by where it happened:

  | Status | Meaning |
  |---|---|
  | `lan_down` | The router does not answer: cable, switch, WiFi or the router itself |
  | `isp_down` | The router answers, nothing beyond it does |
  | `dns_down` | The internet answers, but names do not resolve |
  | `degraded` | Everything answers, but slowly, or HTTPS fails |

  A single lost packet never opens an incident; several bad rounds in a row do.
- **Device inventory.** Every device on the network with its maker, its name
  when it announces one, and whether it is online. Phones that rotate their
  private MAC address stay one device. New devices are flagged and can be
  pushed to your phone.
- **Exposure audit.** Your public IP and its changes, carrier-grade NAT
  detection, and every port a device opened on your router through UPnP.
- **Lag under load.** A bufferbloat test that grades from A+ to F how much
  your latency grows while the connection is full.
- **WiFi by room.** Test each room from your phone's browser and compare them.
- **Dashboard and CLI.** A web dashboard served by the daemon, and commands
  for one-off checks. Everything ships in one binary.

## Requirements

- Linux on x86_64 or ARM64 for the prebuilt binaries, or Rust 1.94 or newer
  to build from source.
- Ping sockets enabled for your user. Most distributions allow them already;
  `lanqoryx doctor` tells you if yours does not, and this enables them:

  ```sh
  sudo sysctl -w net.ipv4.ping_group_range="0 2147483647"
  ```

- Optional: the `CAP_NET_RAW` capability for full device discovery. Without
  it, lanqoryx only lists devices your machine has talked to recently.

## Installation

Download the static binary for your machine from the
[latest release](https://github.com/pablofc18/lanqoryx/releases/latest):

```sh
curl -LO https://github.com/pablofc18/lanqoryx/releases/latest/download/lanqoryx-$(uname -m)-unknown-linux-musl.tar.gz
tar xzf lanqoryx-$(uname -m)-unknown-linux-musl.tar.gz
cd lanqoryx-$(uname -m)-unknown-linux-musl
```

Or build it from source, which leaves the binary in `target/release/`:

```sh
git clone https://github.com/pablofc18/lanqoryx
cd lanqoryx
cargo build --release
```

To try it without installing anything, from the release folder (in a source
checkout, the binary is `target/release/lanqoryx`):

```sh
sudo setcap cap_net_raw+ep lanqoryx   # optional, repeat after every update
./lanqoryx run
```

Then open <http://127.0.0.1:7878>. Data is kept in `~/.local/share/lanqoryx/`.

### As a systemd service

The bundled unit runs lanqoryx as a throwaway system user in a sandbox, with
`CAP_NET_RAW` as its only privilege. From the release folder or a source
checkout:

```sh
sudo install -m755 lanqoryx /usr/local/bin/   # target/release/lanqoryx from source
sudo install -m644 packaging/lanqoryx.service /etc/systemd/system/
sudo systemctl enable --now lanqoryx
```

It reads `/etc/lanqoryx/config.toml`, stores data in `/var/lib/lanqoryx` and
logs to the journal (`journalctl -u lanqoryx`). To remove it:

```sh
sudo systemctl disable --now lanqoryx
sudo rm /etc/systemd/system/lanqoryx.service /usr/local/bin/lanqoryx
sudo rm -rf /var/lib/private/lanqoryx
```

## Usage

| Command | What it does |
|---|---|
| `lanqoryx run` | Starts the daemon and the dashboard |
| `lanqoryx doctor` | Diagnoses the connection once; exits with code 2 if something is wrong |
| `lanqoryx doctor --bufferbloat` | Also runs the lag-under-load test (about 25 s, saturates the connection) |
| `lanqoryx devices` | Lists the devices on the network (`--json` for scripts) |
| `lanqoryx ports` | Shows the public IP, CGNAT status and ports opened through UPnP |

Every command accepts `--config <path>`.

```text
$ lanqoryx doctor
Interface eth0  address 192.168.1.20/24  gateway 192.168.1.1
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

### Testing WiFi from your phone

The dashboard has to be reachable from your network. Set
`listen = "0.0.0.0:7878"` in the configuration and allow the port from your
local network only, for example with ufw:

```sh
sudo ufw allow from 192.168.1.0/24 to any port 7878 proto tcp
```

The dashboard then shows a QR code that opens the test on your phone. Run
lanqoryx on a wired machine, so the WiFi link is what gets measured.

### Notifications

New devices and newly opened ports can be pushed to your phone with
[ntfy](https://ntfy.sh). Install the ntfy app, subscribe to a topic with a
long, hard-to-guess name, and set it in the configuration:

```toml
[notify]
ntfy_url = "https://ntfy.sh/your-long-secret-topic"
```

On the very first run, devices found in the first 10 minutes are not
notified, since everything is new at that point.

## Configuration

Configuration is optional. Copy [`config.example.toml`](config.example.toml)
to `~/.config/lanqoryx/config.toml` (or `/etc/lanqoryx/config.toml` for the
service) and keep only what you want to change. Unknown keys are rejected.

| Key | Default | Purpose |
|---|---|---|
| `listen` | `127.0.0.1:7878` | Dashboard address |
| `monitor.interval_secs` | `5` | Seconds between probe rounds |
| `monitor.wan_targets` | `1.1.1.1`, `8.8.8.8`, `9.9.9.9` | Internet hosts to ping |
| `monitor.retention_days` | `14` | Days of measurements to keep |
| `inventory.enabled` | `true` | Device discovery |
| `inventory.sweep_interval_secs` | `600` | Seconds between ARP sweeps |
| `inventory.presence_timeout_mins` | `30` | Minutes unseen before a device shows as away |
| `exposure.enabled` | `true` | Public IP and UPnP checks |
| `notify.ntfy_url` | unset | ntfy topic for notifications |

## Network activity and privacy

lanqoryx sends no telemetry. With the default configuration, this is
everything it sends:

| When | What | To |
|---|---|---|
| Every 5 s | One ping each | Your router, 1.1.1.1, 8.8.8.8, 9.9.9.9 |
| Every 5 s | A lookup of `example.com` | Your system resolver and 1.1.1.1 |
| Every 5 s | One small HTTPS request | `www.cloudflare.com` |
| Every 5 min | Public IP check | `www.cloudflare.com` |
| Every 5 min | mDNS service query | Your local network |
| Every 10 min | One ARP request per address of your subnet | Your local network |
| Every 30 min, until the router answers | UPnP discovery | Your local network |
| Only when you run it | Lag-under-load test | `speed.cloudflare.com` |
| Only if configured | Notifications | Your ntfy server |

That adds up to roughly 40 MB a day. Raise `monitor.interval_secs` to send less.

## Security

- The dashboard has **no authentication**. It listens on `127.0.0.1` by
  default; if you open it to your network, keep it behind your firewall and
  never expose it to the internet.
- lanqoryx never needs root. Monitoring uses unprivileged sockets, and full
  device discovery needs only `CAP_NET_RAW`.
- It reads ARP, DHCP and mDNS traffic from other devices on your network.
  Run it only on networks you own or administer.

## Limitations

- Linux only.
- IPv4 only for device discovery and the exposure audit.
- Device names depend on what devices announce. Many phones stay anonymous
  until they reconnect to the WiFi.
- The port audit needs a router with UPnP enabled. If yours has it disabled,
  lanqoryx says so, and devices cannot open ports on it by themselves.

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

- **Monitoring** uses Linux ping sockets, so ICMP needs no privileges. The
  outage classifier is a pure state machine with hysteresis
  ([`src/monitor/classify.rs`](src/monitor/classify.rs)).
- **Discovery** reads only ARP, DHCP and mDNS frames through an `AF_PACKET`
  socket with a classic BPF filter. Vendors come from the IEEE OUI registry
  bundled in [`data/oui.tsv`](data/oui.tsv); rotating private MACs are merged
  by DHCP client identifier or host name
  ([`src/inventory/identity.rs`](src/inventory/identity.rs)).
- **The UPnP audit** is a small SSDP and SOAP client for Internet Gateway
  Devices ([`src/upnp.rs`](src/upnp.rs)).
- **Storage** is SQLite in WAL mode with embedded migrations.

Built with `tokio`, `axum`, `sqlx`, `hickory-dns`, `reqwest` (rustls),
`rtnetlink` and `etherparse`. Charts use [uPlot](https://github.com/leeoniya/uPlot).

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs these checks on every push and pull request, plus a build with the
minimum supported Rust version. To refresh the vendor registry, run
`scripts/update_oui.py`.

## Documentation

The [`docs/`](docs/README.md) folder explains in depth how lanqoryx works,
every configuration key, the HTTP API, the database, deployment and the release
process. Start with its [index](docs/README.md).

## License

[MIT](LICENSE). Bundled third-party assets keep their own licenses; see
[`web/vendor/README.md`](web/vendor/README.md).
