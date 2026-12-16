# Development

## Building

Rust 1.94 or newer (the minimum is declared as `rust-version` in
[`Cargo.toml`](../Cargo.toml)).

```sh
cargo build --release
```

The dashboard files in [`web/`](../web/), the migrations and the vendor
registry are compiled into the binary, so any change to them needs a rebuild.
To run the result with full device discovery, see
[Deployment](deployment.md#permissions); remember that every build drops the
`CAP_NET_RAW` capability from the binary.

## Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

- Clippy runs with the `pedantic` group on, configured in `Cargo.toml`;
  [`clippy.toml`](../clippy.toml) lists words that only look like code.
- One test is ignored by default because it needs ping sockets:
  `cargo test -- --ignored` runs it.
- The core logic (classifier, identity rules, packet parsers, grading) is pure
  and tested directly. Prefer keeping new logic the same way: decide in a pure
  function, do the I/O around it.

## Continuous integration

[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) runs on every push to
`main` and every pull request:

- `check`: format, clippy and tests on stable Rust.
- `msrv`: tests on Rust 1.94, the minimum supported version.

## Releases

[`.github/workflows/release.yml`](../.github/workflows/release.yml) builds and
publishes releases.

To cut one:

1. Set the new `version` in `Cargo.toml`, run `cargo build` so `Cargo.lock`
   follows, and commit.
2. Tag the commit and push the tag:

   ```sh
   git tag -a v0.2.0 -m "lanqoryx 0.2.0"
   git push origin v0.2.0
   ```

The workflow then:

1. Builds static binaries for `x86_64-unknown-linux-musl` and
   `aarch64-unknown-linux-musl` (the ARM one natively on an ARM runner), with
   `--locked`.
2. Checks that each binary is static and runs.
3. Packs each one with the README, the license, the example configuration and
   the systemd unit as `lanqoryx-<target>.tar.gz`, with a `.sha256` file.
4. Checks that the tag matches the version in `Cargo.toml`, and publishes a
   GitHub release with generated notes.

Asset names carry no version, so
`https://github.com/pablofc18/lanqoryx/releases/latest/download/lanqoryx-<target>.tar.gz`
always points to the newest release.

Static musl binaries run on any Linux distribution, old or new, including
Raspberry Pi OS.

**Dry run.** Starting the workflow by hand (Actions tab, or
`gh workflow run release.yml --ref <branch>`) builds and uploads the archives
as workflow artifacts without publishing anything.

## Vendored assets

[`web/vendor/`](../web/vendor/) holds the chart library (uPlot) and the font
(Atkinson Hyperlegible Next). Their versions and licenses are listed in
[`web/vendor/README.md`](../web/vendor/README.md). To update one, replace the
file and update that table.

## Vendor registry

[`data/oui.tsv`](../data/oui.tsv) maps MAC prefixes to manufacturers, from the
IEEE MA-L registry. Refresh it with:

```sh
scripts/update_oui.py              # downloads the registry
scripts/update_oui.py oui.csv      # or uses a file downloaded by hand
```

## README images

The logo and the dashboard screenshot live in
[`.github/assets/`](../.github/assets/). For a new screenshot, let the daemon
run for about an hour first so the latency chart is full, capture the
dashboard at 1280 px wide in the light theme, and use invented data: show no real
public IP, personal device names or MAC addresses. A MAC address can place a
router on a map, so use documentation addresses from RFC 7042
(`00:00:5e:00:53:xx`) in the screenshot and in tests.
