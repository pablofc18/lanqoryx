# Device inventory

The inventory lists every device on the network with its maker, its name when
it announces one, and whether it is online. Code:
[`src/inventory.rs`](../src/inventory.rs) and the modules under
[`src/inventory/`](../src/inventory/).

## Discovery sources

Every source produces *observations*: a MAC, maybe an IP, and whatever else the
packet revealed (host name, mDNS names and services, DHCP details). They are
all folded into the device list by the same code.

| Source | Needs | Cadence | Reveals |
|---|---|---|---|
| Kernel neighbor table (netlink) | Nothing | Every `inventory.neighbor_interval_secs` (30 s) | MAC and IP of devices this computer talked to recently |
| mDNS queries on a UDP socket | Nothing | Every `inventory.mdns_interval_secs` (5 min) | Names and services of devices that answer unicast |
| ARP sweep | `CAP_NET_RAW` | Every `inventory.sweep_interval_secs` (10 min) | Every device that answers ARP on the subnet |
| Passive capture of ARP, DHCP and mDNS | `CAP_NET_RAW` | Continuous | Host names, DHCP client ids and fingerprints, mDNS names and services |

The privileged sources share one `AF_PACKET` socket with a classic BPF filter
([`src/inventory/rawsock.rs`](../src/inventory/rawsock.rs)), so the kernel
hands lanqoryx only ARP, DHCP and mDNS frames, never other traffic.

### Capture modes

The dashboard and the API report how much lanqoryx can see:

| Mode | Meaning |
|---|---|
| `full` | `CAP_NET_RAW` is available: sweeps and passive capture run |
| `limited` | No `CAP_NET_RAW`: only the neighbor table and mDNS queries. The dashboard shows how to grant it |
| `disabled` | `inventory.enabled = false` |
| `starting` | The inventory has not started yet |

The ARP sweep is skipped on subnets with more than `inventory.max_sweep_hosts`
(1024) addresses, to stay polite on large networks.

## Identity: one device, several MACs

A device is a row in `devices` and owns one or more MACs in `device_macs`.
Phones and laptops use private (locally administered) MACs that rotate, so a
new MAC does not always mean a new device. When a never-seen private MAC shows
up, `identity::Inventory::match_randomized` tries to attach it to an existing
device that also uses private MACs:

1. **DHCP client identifier** (option 61). When it is an opaque id (a DUID) it
   survives a MAC rotation. When it embeds the MAC it changes with it and never
   matches.
2. **Host name**, compared case-insensitively, only when exactly one device has
   it. Generic names such as `iphone`, `android` or `macbook-pro` never merge.

If nothing matches, the MAC becomes a new device. Devices with
factory-assigned MACs are never merged.

## Names

The name shown for a device is the first available of
(`inventory::display_name`):

1. The name the user gave it in the dashboard (`label`).
2. Its mDNS instance name, such as "Living Room TV".
3. Its host name, from DHCP or mDNS.
4. Its maker, such as "Apple device", from the vendor registry.
5. "Device with a private address" or "Unknown device".

The router, when it announces no name, is shown as "Router".

Not every announced name is meant for people, so two rules filter them
([`src/inventory/packet.rs`](../src/inventory/packet.rs)):

- **Only services that name the device count.** An mDNS instance name is
  used only for services whose instance is the device itself (AirPlay,
  Chromecast, Spotify Connect, HomeKit, printers, SMB, `_device-info` and a few
  more, listed in `DEVICE_NAMING_SERVICES`). Others name something the device
  runs: an iMac announcing `_http._tcp` as "phpMyAdmin on greg-iMac" is not
  named after that page.
- **Generated ids are hidden.** A name with a run of 16 or more hex digits
  (dashes ignored) is an id, not a name: Android's
  `nearby-presence-nsd-<uuid>` or a phone sending a UUID as its DHCP host name.
  Such host names are still stored, because they help recognize the device
  across MAC rotations, but are never shown.

The maker comes from the IEEE registry bundled in
[`data/oui.tsv`](../data/oui.tsv). Private MACs have no maker by design.

## Online and away

A device is online when it was seen in the last
`inventory.presence_timeout_mins` (30) minutes, and away otherwise. Phones
asleep with the screen off often stop answering ARP, so they show as away
until they are used again. Keep the timeout at least twice the sweep interval,
or sleeping devices flicker between online and away; lanqoryx warns at startup
when it is shorter.

`last_seen` is written to the database at most once a minute per device;
other changes are written right away.

## New devices and notifications

A device seen for the first time is tagged "New" in the dashboard until the
user marks it as known. With ntfy configured (see
[Configuration](configuration.md)), a push notification is sent 30 seconds
after the device appears, so DHCP and mDNS have time to fill in a name first,
and only if the device was not marked as known in the meantime.

On the very first run everything is new, so nothing is notified during the
first 10 minutes.

## `lanqoryx devices`

Runs the same sources once for `--wait` seconds (8 by default) and prints the
devices it found, or JSON with `--json`. It does not use the daemon's
database.
