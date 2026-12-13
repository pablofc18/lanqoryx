# Storage

Everything lanqoryx remembers is in one SQLite file. Code:
[`src/store.rs`](../src/store.rs) and [`migrations/`](../migrations/).

## Location

| How lanqoryx runs | Database |
|---|---|
| By hand | `~/.local/share/lanqoryx/lanqoryx.db` |
| As the systemd service | `/var/lib/lanqoryx/lanqoryx.db` |
| With `database` set | That path |

The two default locations are separate: switching from running by hand to the
service starts with an empty history.

## Settings

- **WAL journal**, so the dashboard reads while the monitor writes.
- **`synchronous = NORMAL`**. With WAL this syncs only at checkpoints instead of
  on every write. Syncing on every insert stalled for seconds on busy
  copy-on-write filesystems like btrfs. A power cut can lose the last moments
  of samples, never corrupt the file.
- **One writer**: the daemon. Copy the file only while lanqoryx is stopped, or
  use `sqlite3 lanqoryx.db ".backup copy.db"`.

## Tables

| Table | One row per | Written by |
|---|---|---|
| `samples` | Probe result (time, probe, ok, round trip, error) | [Monitor](monitoring.md), every round |
| `incidents` | Confirmed outage or slowdown, open while `ended_at` is NULL | Monitor |
| `bufferbloat_runs` | [Lag-under-load](bufferbloat.md) test run | Dashboard or `doctor --bufferbloat` |
| `devices` | Physical device, with its names, maker, DHCP details, user label and known flag | [Inventory](inventory.md) |
| `device_macs` | MAC address, pointing to its device | Inventory |
| `port_mappings` | UPnP port mapping, open while `removed_at` is NULL | [Exposure audit](exposure.md) |
| `public_ips` | Period with the same public IP | Exposure audit |
| `wifi_tests` | [WiFi survey](wifi-survey.md) result | WiFi test page |

All times are Unix milliseconds. The schema with comments is in the migration
files.

## Retention and size

Only `samples` grows quickly: with the defaults, about 7 rows per round, every
5 seconds. Rows older than `monitor.retention_days` (14) are deleted once an
hour. Everything else is small and kept until deleted by hand.

## Migrations

Migrations are SQL files in [`migrations/`](../migrations/), embedded in the
binary and applied in order at startup by sqlx, which records them in
`_sqlx_migrations`.

Rules when changing the schema:

- Add a new file with the next number, such as `0006_something.sql`. Never edit
  a migration that has been released: sqlx stores a checksum of each applied
  migration and refuses to start when one changed.
- A migration that only exists on an unreleased branch may still change. A
  local database that already applied the old version needs its row removed
  from `_sqlx_migrations`, after a backup, so it runs again.
- Keep migrations forward-only and safe on existing data.
