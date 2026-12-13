# Configuration

Configuration is optional: every key has a default, and a file needs only the
keys that change. Unknown keys are rejected, so a typo fails at startup instead
of being ignored. Code: [`src/config.rs`](../src/config.rs). A commented copy of
every default is in [`config.example.toml`](../config.example.toml).

## Where it is read from

| How lanqoryx runs | File |
|---|---|
| By hand | `~/.config/lanqoryx/config.toml` (the XDG config dir) |
| As the systemd service | `/etc/lanqoryx/config.toml` |
| Any command with `--config <path>` | That file, which must exist |

A missing default file is fine; a missing file given with `--config` is an
error. Changes take effect on the next start.

## Top level

| Key | Default | Purpose |
|---|---|---|
| `listen` | `"127.0.0.1:7878"` | Address of the dashboard and API. Use `"0.0.0.0:7878"` to reach it from other devices, for example for the [WiFi survey](wifi-survey.md) |
| `database` | XDG data dir | SQLite file. By default `~/.local/share/lanqoryx/lanqoryx.db`, or `/var/lib/lanqoryx/lanqoryx.db` for the service |

## `[monitor]`

See [Connection monitor](monitoring.md) for how these are used.

| Key | Default | Purpose |
|---|---|---|
| `interval_secs` | `5` | Seconds between probe rounds. Raise it to send less traffic |
| `timeout_ms` | `1500` | Timeout of each probe. HTTPS gets twice this |
| `gateway` | detected | Router address to ping. Set it only if detection picks the wrong one |
| `wan_targets` | `["1.1.1.1", "8.8.8.8", "9.9.9.9"]` | Internet hosts to ping. The internet counts as up while any answers. The first one is also the bufferbloat ping target |
| `dns_domain` | `"example.com"` | Name the DNS probes resolve |
| `dns_direct` | `"1.1.1.1"` | Public resolver queried directly, bypassing the system resolver |
| `http_url` | `"https://www.cloudflare.com/cdn-cgi/trace"` | URL the HTTPS probe fetches. Use a small, reliable page |
| `open_after` | `3` | Bad rounds in a row before an incident opens |
| `close_after` | `3` | Good rounds in a row before it closes |
| `lan_degraded_ms` | `50.0` | Router round trip above this counts as degraded. Routers answer pings to themselves slowly, so keep it generous |
| `wan_degraded_ms` | `150.0` | Best internet round trip above this counts as degraded |
| `retention_days` | `14` | Days of probe samples to keep |

## `[inventory]`

See [Device inventory](inventory.md).

| Key | Default | Purpose |
|---|---|---|
| `enabled` | `true` | Device discovery |
| `sweep_interval_secs` | `600` | Seconds between ARP sweeps (needs `CAP_NET_RAW`, minimum 30) |
| `mdns_interval_secs` | `300` | Seconds between mDNS service queries |
| `neighbor_interval_secs` | `30` | Seconds between reads of the kernel neighbor table (minimum 5) |
| `presence_timeout_mins` | `30` | Minutes unseen before a device shows as away. Keep it at least twice the sweep interval |
| `max_sweep_hosts` | `1024` | Subnets with more addresses are not swept |

## `[exposure]`

See [Exposure audit](exposure.md).

| Key | Default | Purpose |
|---|---|---|
| `enabled` | `true` | Public IP and UPnP checks |
| `interval_secs` | `300` | Seconds between checks (minimum 60) |
| `public_ip_url` | `"https://www.cloudflare.com/cdn-cgi/trace"` | Plain-text endpoint with an `ip=` line, fetched over IPv4 |

## `[notify]`

Push notifications through [ntfy](https://ntfy.sh), for new devices and for
ports opened to the internet. Unset means no notifications.

| Key | Default | Purpose |
|---|---|---|
| `ntfy_url` | unset | Topic URL, such as `"https://ntfy.sh/a-long-secret-topic"` or one on a self-hosted server |
| `ntfy_token` | unset | Access token for protected topics |

Anyone who knows a public ntfy topic name can read it, so pick a long,
hard-to-guess name, or use a protected topic with a token. The token is a
secret: keep the config file readable only by you (`chmod 600`).

## Example

```toml
listen = "0.0.0.0:7878"

[monitor]
interval_secs = 10

[notify]
ntfy_url = "https://ntfy.sh/my-long-secret-topic-name"
```
