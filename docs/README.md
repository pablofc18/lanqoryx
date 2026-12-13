# lanqoryx documentation

This folder holds the project documentation: how lanqoryx works inside, how to
run and configure it, and how to work on it. The [main README](../README.md) is
the short introduction for users; the files here go deeper.

Every page describes the code as it is. When behavior changes, update the page
that covers it in the same commit.

## Using lanqoryx

| Page | What it covers |
|---|---|
| [Deployment](deployment.md) | Permissions it needs, running it by hand or as a systemd service, starting it on demand, logs, upgrading and removing it |
| [Configuration](configuration.md) | Every configuration key, its default and when to change it |

## How it works

| Page | What it covers |
|---|---|
| [Architecture](architecture.md) | The process, its background tasks, the source tree and how data flows between them |
| [Connection monitor](monitoring.md) | The probes, how outages are classified, incidents, and `lanqoryx doctor` |
| [Device inventory](inventory.md) | How devices are discovered, recognized across private MAC rotations, named, and shown as online or away |
| [Exposure audit](exposure.md) | Public IP tracking, carrier-grade NAT detection and the UPnP port audit |
| [Lag under load](bufferbloat.md) | The bufferbloat test and its grades |
| [WiFi survey](wifi-survey.md) | The per-room WiFi test run from a phone's browser |
| [Storage](storage.md) | The SQLite database, its tables, migrations and retention |
| [HTTP API](api.md) | The JSON endpoints the dashboard uses |

## Working on lanqoryx

| Page | What it covers |
|---|---|
| [Development](development.md) | Building, checks, CI, cutting a release, vendored assets and the vendor registry |
