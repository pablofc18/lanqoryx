# Connection monitor

The monitor answers one question: when the connection fails, where does it
fail? Code: [`src/monitor.rs`](../src/monitor.rs) and
[`src/monitor/classify.rs`](../src/monitor/classify.rs).

## A probe round

Every `monitor.interval_secs` (5 s by default), all probes run at the same
time, each with a timeout of `monitor.timeout_ms` (1.5 s):

| Probe | Sample name | What it does |
|---|---|---|
| Gateway | `gateway` | One ping to the router |
| Internet | `wan:<ip>` | One ping to each of `monitor.wan_targets` (1.1.1.1, 8.8.8.8, 9.9.9.9) |
| System DNS | `dns:system` | Resolves `monitor.dns_domain` with the system resolver, the one apps use |
| Direct DNS | `dns:<ip>` | Resolves the same name at `monitor.dns_direct` (1.1.1.1), bypassing the system resolver |
| HTTPS | `https` | One GET to `monitor.http_url`, with twice the probe timeout |

Each ping runs in its own task, so its reply is timed as soon as it arrives
instead of waiting behind DNS or TLS work. Pings use Linux ping sockets
(`SOCK_DGRAM` with `IPPROTO_ICMP`), which need no privileges
([`src/monitor/icmp.rs`](../src/monitor/icmp.rs)).

The first round after startup is a warm-up and is not recorded: it pays for
ARP, the TLS handshake and cold caches, which would show up as a false spike.

Every probe result is stored as a row in the `samples` table. See
[Storage](storage.md).

## Classifying a round

Each round is reduced to four facts: the gateway round trip, the best round
trip among the internet targets, whether the system DNS answered, and whether
HTTPS succeeded. `classify::instant` turns them into one status:

| Status | Condition |
|---|---|
| `lan_down` | Neither the router nor any internet target answers |
| `isp_down` | The router answers, no internet target does |
| `dns_down` | The internet answers, the system resolver does not |
| `degraded` | Everything answers, but HTTPS fails, or the best internet round trip is above `monitor.wan_degraded_ms` (150 ms), or the gateway is above `monitor.lan_degraded_ms` (50 ms) |
| `ok` | Everything answers in time |

Some routers ignore pings to themselves, so a silent router alone never means
`lan_down`: the internet must be silent too.

The direct DNS probe does not affect the status. It is there to explain a
`dns_down`: if the direct resolver works while the system one fails, the
problem is the configured resolver, often the router's, and not DNS as a
whole.

## Hysteresis and incidents

A single lost packet should not raise an alarm, and a single good round should
not end one. `classify::Classifier` debounces the instant statuses:

- **Opening.** From `ok`, an incident opens after `monitor.open_after` (3) bad
  rounds in a row. The kind may change between those rounds (for example
  `lan_down` then `isp_down` while the router reboots); the incident takes the
  worst kind seen.
- **Changing kind.** During an incident, the kind switches only when a new
  kind holds for `open_after` rounds in a row.
- **Closing.** The incident closes after `monitor.close_after` (3) good rounds
  in a row.

Severity order, from worst: `lan_down`, `isp_down`, `dns_down`, `degraded`.

Incidents are stored with their kind, start, end and a text summary of the
round that confirmed them. The start is backdated to the first bad round of the
streak. An incident left open by a crash or a stop is closed on the next start.

## History and retention

The dashboard charts come from the `samples` table, aggregated into about 300
buckets per chart (never finer than one round): average and maximum round trip
and the fraction of failed probes per bucket. Samples older than
`monitor.retention_days` (14) are deleted once an hour.

## `lanqoryx doctor`

A one-shot version of the monitor ([`src/doctor.rs`](../src/doctor.rs)): it
runs five rounds, prints the median and maximum round trip and the loss of each
probe, and explains the verdict in plain words. It exits with code 2 when the
verdict is not `ok`, so scripts can use it.

`--bufferbloat` adds the [lag-under-load test](bufferbloat.md).
