# HTTP API

The daemon serves a JSON API on the `listen` address, next to the dashboard
that uses it. Code: [`src/web.rs`](../src/web.rs) and
[`src/wifi.rs`](../src/wifi.rs).

The API has **no authentication**, like the dashboard. Anyone who can reach the
port can read the data, rename devices and start a test that saturates the
connection. Keep it on `127.0.0.1`, or on the LAN behind a firewall.

All times are Unix milliseconds. Round trips are milliseconds. On an internal
error an endpoint answers `500` with the error as plain text.

## Status and history

### `GET /api/status`

The live state, updated every probe round.

| Field | Meaning |
|---|---|
| `status` | Confirmed status: `ok`, `degraded`, `dns_down`, `isp_down` or `lan_down` (see [Connection monitor](monitoring.md)) |
| `instant` | Status of the last round alone, before debouncing |
| `since` | When the confirmed status started |
| `last_round` | When the last round ran |
| `last_samples` | The last round's samples: `ts`, `probe`, `ok`, `rtt_ms`, `error` |
| `interval_secs` | Seconds between rounds |
| `thresholds` | `lan_degraded_ms` and `wan_degraded_ms` |
| `lan` | Interface, address, prefix length, gateway and MAC, or null without a default route |

### `GET /api/series?minutes=60`

Probe history aggregated for charts. `minutes` goes from 5 to 43200 (30 days)
and defaults to 60.

Returns `bucket_ms` (bucket width, about 1/300 of the span and never below one
round), `since`, and `points`: one entry per probe and bucket with `probe`,
`bucket`, `avg_rtt_ms`, `max_rtt_ms` and `loss` (0 to 1).

### `GET /api/incidents`

The last 100 incidents, newest first: `id`, `kind`, `started_at`, `ended_at`
(null while open) and `detail`.

## Lag under load

### `GET /api/bufferbloat`

`running` (the current phase, `idle`, `download` or `upload`, or null),
`error` from the last run if it failed, and `runs`, the last 20 results. See
[Lag under load](bufferbloat.md).

### `POST /api/bufferbloat`

Starts a test. Answers `202 Accepted`, or `409 Conflict` when one is already
running. Poll `GET /api/bufferbloat` for progress.

## Devices

### `GET /api/devices`

`capture` (`full`, `limited`, `disabled` or `starting`) and `devices`. Each
device has its stored fields (`id`, `first_seen`, `last_seen`, `ip`,
`hostname`, `mdns_name`, `services`, `vendor`, `vendor_class`,
`dhcp_fingerprint`, `client_id`, `random_mac`, `label`, `known`) plus:

| Field | Meaning |
|---|---|
| `macs` | Every MAC address the device used |
| `online` | Seen within the presence timeout |
| `this_computer` | The machine lanqoryx runs on |
| `router` | The gateway |
| `display_name` | The name to show (see [Device inventory](inventory.md#names)) |
| `friendly_hostname` | The host name, or null when it is a generated id |

### `PATCH /api/devices/{id}`

Body: `{"label": "Kitchen speaker", "known": true}`, both optional. An empty
`label` clears it. Answers `204`, `404` for an unknown device, or `422` for a
label over 80 characters.

## Exposure

### `GET /api/exposure`

The last [exposure check](exposure.md): `enabled`, `checked_at`, `public_ip`,
`public_ip_error`, `upnp` (`not_checked`, `unavailable`, `available` or
`error`), `upnp_error`, `gateway_name`, `router_wan_ip`, `cgnat` (null when
unknown), `wan_bytes` (received and sent), `mappings` (open port mappings with
the LAN `device_name` when known) and `public_ip_history`.

## WiFi survey

Used by the page at `/wifi`. See [WiFi survey](wifi-survey.md).

| Endpoint | Purpose |
|---|---|
| `GET /api/wifi` | `url`: the address phones should open, or null while listening on loopback only |
| `GET /api/wifi/qr.svg` | That address as a QR code, `404` while listening on loopback only |
| `GET /api/wifi/ws` | WebSocket that echoes every message, for latency |
| `GET /api/wifi/download?bytes=N` | Streams `N` bytes of incompressible data, at most 256 MiB |
| `POST /api/wifi/upload` | Reads and discards the body, answers `{"bytes": N}` |
| `GET /api/wifi/results` | The last 500 results |
| `POST /api/wifi/results` | Saves a result: `room` (1 to 40 characters), `latency_ms`, `p95_ms`, `jitter_ms`, `download_mbps`, `upload_mbps`. Answers `201`, or `422` when invalid |
| `DELETE /api/wifi/results/{id}` | Deletes one result. Answers `204`, or `404` |
