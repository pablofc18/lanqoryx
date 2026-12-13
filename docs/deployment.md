# Deployment

lanqoryx runs on any Linux machine on the home network. A wired machine gives
the most accurate picture: over WiFi, WiFi problems mix with everything else.

## Permissions

lanqoryx never needs root.

| Feature | Needs | Without it |
|---|---|---|
| Monitoring (ping) | Ping sockets allowed for the user's group | lanqoryx refuses to start and says how to enable them |
| Full device discovery | `CAP_NET_RAW` | Only devices this computer talked to recently are listed |

**Ping sockets.** Most distributions allow them. `lanqoryx doctor` says if
yours does not; this enables them until reboot, and a file in
`/etc/sysctl.d/` makes it permanent:

```sh
sudo sysctl -w net.ipv4.ping_group_range="0 2147483647"
```

**`CAP_NET_RAW`** lets lanqoryx open the packet socket for ARP sweeps and
passive DHCP and mDNS capture. Nothing else. The systemd service grants it on
its own. When running by hand, give it to the binary:

```sh
sudo setcap cap_net_raw+ep /path/to/lanqoryx
```

A capability belongs to the file, so it is lost every time the binary is
replaced, for example on each `cargo build`. Set it again afterwards.

## Running by hand

```sh
./lanqoryx run
```

It runs until Ctrl-C, logs to the terminal, stores data in
`~/.local/share/lanqoryx/` and reads `~/.config/lanqoryx/config.toml` if it
exists. The dashboard is at <http://127.0.0.1:7878>.

## As a systemd service

The unit in [`packaging/lanqoryx.service`](../packaging/lanqoryx.service) runs
lanqoryx as a throwaway system user (`DynamicUser`) in a sandbox: read-only
system, no access to home directories, only the network address families it
uses, and `CAP_NET_RAW` as its only privilege. It reads
`/etc/lanqoryx/config.toml` and stores data in `/var/lib/lanqoryx`.

Install it, from a release folder or a source checkout (where the binary is
`target/release/lanqoryx`):

```sh
sudo install -m755 lanqoryx /usr/local/bin/
sudo install -m644 packaging/lanqoryx.service /etc/systemd/system/
sudo systemctl daemon-reload
```

Then pick one of two ways to use it.

**Always on**, started at boot:

```sh
sudo systemctl enable --now lanqoryx
```

**On demand**, installed but started only when you want:

```sh
sudo systemctl start lanqoryx     # turn on
sudo systemctl stop lanqoryx      # turn off
systemctl status lanqoryx         # is it running?
```

While it is stopped nothing is measured, so the charts show gaps and outages in
those periods are not recorded.

## Logs

| How it runs | Where the logs go |
|---|---|
| By hand | The terminal |
| As the service | The journal: `journalctl -u lanqoryx -f` to follow, `-b` for this boot, `--since today` |

The default level is `info`: startup, the interface and capture mode, status
changes, new devices, opened ports, warnings and errors. For more detail set
`RUST_LOG`, for example `RUST_LOG=debug ./lanqoryx run`. For the service, add
it with `sudo systemctl edit lanqoryx`:

```ini
[Service]
Environment=RUST_LOG=debug
```

and restart it.

## Upgrading

Replace the binary and restart. Database migrations run on their own at
startup. When running by hand, set `CAP_NET_RAW` again on the new binary.

```sh
sudo install -m755 lanqoryx /usr/local/bin/
sudo systemctl restart lanqoryx
```

## Removing

```sh
sudo systemctl disable --now lanqoryx
sudo rm /etc/systemd/system/lanqoryx.service /usr/local/bin/lanqoryx
sudo rm -rf /var/lib/private/lanqoryx    # the service's data
rm -rf ~/.local/share/lanqoryx           # data from running by hand
```

## Security

- The dashboard and the [API](api.md) have no authentication. Keep `listen` on
  `127.0.0.1`, or, to use it from other devices, on the LAN with the port
  allowed only from the local network. Never expose it to the internet.
- lanqoryx reads ARP, DHCP and mDNS traffic from other devices. Run it only on
  networks you own or administer.
- What it sends over the network, and to whom, is listed in the
  [main README](../README.md#network-activity-and-privacy).
