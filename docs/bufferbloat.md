# Lag under load

Bufferbloat is what makes video calls stutter and games lag while someone else
downloads: the router or modem queues too much data, and every packet waits in
that queue. The test measures how much latency grows when the connection is
full. Code: [`src/monitor/bufferbloat.rs`](../src/monitor/bufferbloat.rs).

It runs only on demand, from the dashboard's "Run the test" button or
`lanqoryx doctor --bufferbloat`, because it saturates the connection for about
25 seconds. Only one run at a time is allowed.

## Phases

| Phase | Length | Load |
|---|---|---|
| Idle | 5 s | None |
| Download | 10 s | 4 parallel downloads from `https://speed.cloudflare.com/__down` |
| Upload | 10 s | 4 parallel uploads to `https://speed.cloudflare.com/__up` |

During every phase lanqoryx pings the first of `monitor.wan_targets` every
200 ms. The first 1.5 s of each loaded phase are ignored, while the load ramps
up. Uploads send incompressible data, so compression along the path cannot
hide the load.

## Result and grade

The result stores the median ping of each phase and the throughput of the
download and upload phases. The added latency is the worse of the two loaded
medians minus the idle median, and it sets the grade:

| Grade | Added latency |
|---|---|
| A+ | under 5 ms |
| A | under 30 ms |
| B | under 60 ms |
| C | under 200 ms |
| D | under 400 ms |
| F | 400 ms or more |

The throughput is a side effect, not a speed test: it is what four streams
reached in ten seconds, and it can be lower than the contracted speed.

Results are kept in `bufferbloat_runs`; the API returns the last 20.

## Improving a bad grade

A poor grade is fixed on the router, not on the computer: enable smart queue
management (often called SQM, fq_codel, cake or "QoS" with automatic
bandwidth) and set it slightly below the real line speed.
