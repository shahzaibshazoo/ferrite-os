# netd

Network daemon for Ferrite OS (`user/netd`).

`netd` manages network interface discovery and link monitoring, static IPv4 and DHCPv4 configuration, atomic `/etc/resolv.conf` updates, SNTPv4 clock synchronisation, RFC 6762 and RFC 6763 multicast DNS and DNS-SD responses (`HOSTNAME.local`, `_ssh._tcp`, `_rfb._tcp`), and a local control socket (`netd`).

See `docs/modules/netd.md` for full configuration keys, protocol details, and control socket commands.

## Usage

```text
netd [-c PATH] [-s NAME] [-r PATH] [--check] [--once] [-v]
```

* `-c, --config PATH`: configuration file path (default `/etc/ferrite.conf`).
* `-s, --socket NAME`: override local control socket name (default `netd`).
* `-r, --resolv PATH`: override resolver file path (default `/etc/resolv.conf`).
* `--check`: validate configuration and exit with status 0 on success.
* `--once`: run one discovery and sync cycle and exit.
* `-v, --verbose`: log additional diagnostics to stderr.

## Verification

```sh
cargo fmt --check -p netd
cargo test -p netd
cargo clippy -p netd --tests -- -D warnings
cargo build -p netd --release --target aarch64-unknown-none
cargo clippy -p netd --target aarch64-unknown-none -- -D warnings
```
