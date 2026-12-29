# sshd, the SSH server with SFTP

* State: **implemented and tested on host, builds for aarch64-unknown-none**
* Paths: `user/sshd`
* Builds on: [ssh](ssh.md), [users](users.md), [sh](sh.md)

## Task

The network login of the system. Uses fe-ssh for the protocol, fe-users for accounts, fe-ulib for everything else.
- Listener on port 22 from /etc/sshd.conf (port, address, password login yes or no, root login is always refused, allowed users, idle limits). One process per connection ("sshd --session" with the socket as a descriptor), at most 10 connections that are not logged in and 3 per address, 60 seconds to log in, 6 attempts, growing delay per address after failures, log lines in /var/log/auth.log with address, user and fingerprint.
- Host key in /etc/ssh/host_ed25519 (0600), created on the first start from kernel random numbers, fingerprint in the log.
- Public keys from ~/.ssh/authorized_keys with the strict ownership and permission checks of OpenSSH. Passwords through fe-users.
- After login: pseudo terminal with size, terminal modes and TERM, login shell in a new session with the right environment, exec, window changes, signals, exit status and exit signal, end of file in both directions, large transfers at full speed without unbounded buffers, port forwarding with -L and -R within the limits of the user (after login the session process gives up root and runs as the user, so that sockets belong to the user), agent forwarding is not needed.
- SFTP subsystem version 3 as its own program user/sshd/src/bin/sftp-server.rs with extensions posix-rename, statvfs, fsync, hardlink and limits, all operations, many requests in flight, correct attributes and long names, works with scp and sftp of OpenSSH, sshfs and graphical clients. Paths from the client are handled with the rights of the user.
- A command "ssh-keygen-host" is not needed. "sshd --test" checks the configuration.
Test on the laptop as the current user with the real OpenSSH 10.6 client on a free high port (an option or environment variable for tests that skips changing the user and uses a temporary account database): interactive shell with a pseudo terminal through python3 -I pty or script, exec, exit codes, scp and sftp in both directions with checksums, directories, renames, 200 MB files with speed, ssh -L and -R, wrong passwords, limits, 5 parallel sessions, killed clients leave nothing behind. Use -F /dev/null, temporary known_hosts and keys, never the user's own files. Stop everything at the end.

## Notes for users of this module

Binaries built from `user/sshd`:
- `sshd`: listener daemon and per-connection session worker (`sshd --session --fd <N>`).
- `sftp-server`: standalone SFTP protocol version 3 subsystem (`user/sshd/src/bin/sftp-server.rs`), invoked by `sshd` as the logged-in user.

Configuration (`/etc/sshd.conf`, key = value format parsed with `fe-util`):
- `port` (default `22`, range `1..=65535`), `listen_address` (default `0.0.0.0`), `host_key` (default `/etc/ssh/host_ed25519`), `sftp_server` (default `/bin/sftp-server`).
- `password_auth` (default `yes`), `publickey_auth` (default `yes`), `permit_root_login` (always refused, setting `yes` fails validation), `allowed_users` (space or comma separated user list, `root` is rejected).
- `allow_forwarding` (default `yes`), `gateway_ports` (default `no`).
- `max_startups` (default `10`), `max_startups_per_addr` (default `3`), `max_connections` (default `64`), `login_grace_time` (default `60` s), `max_auth_tries` (default `6`), `max_channels` (default `16`), `channel_window` (default `524288` bytes), `client_alive_interval` (default `60` s), `client_alive_count_max` (default `3`), `idle_timeout` (default `0` s, disabled), `rekey_bytes` (default `1073741824`), `rekey_seconds` (default `3600`), `banner`.

Command line flags:
- `-f, --config PATH`: configuration file path.
- `-t, --test`: validate configuration and exit with code 0 on success.
- `-p, --port PORT`: override listening port (`0` binds an ephemeral free port).
- `--listen ADDR`, `--host-key PATH`, `--sftp-server PATH`, `--port-file PATH`.
- `--root DIR` (or `FE_SSHD_ROOT`): alternate root directory for `/etc`, `/var/log/auth.log` and user homes during host tests.
- `--no-switch-user` (or `FE_SSHD_NO_SWITCH_USER=1`): skip `setuid`/`setgid` for unprivileged host tests.
- `--no-auth-delay` (or `FE_SSHD_NO_AUTH_DELAY=1`): skip authentication failure sleep delays during automated tests.

Architecture and security notes:
- The listener opens the host Ed25519 key (creating it atomically with mode `0600` from `fe_ulib::random::fill` if absent), logs its `SHA256:` fingerprint and listening address to `/var/log/auth.log`, and spawns `sshd --session` per accepted socket with a status pipe so unauthenticated startup limits (`max_startups`, `max_startups_per_addr`) drop immediately once login succeeds.
- Password verification runs through `fe_users::Database::authenticate` with constant-time Argon2id and per-address throttling (`auth_throttle`). Public-key verification enforces OpenSSH strict ownership and non-group/world-writable checks on `<home>`, `<home>/.ssh`, and `<home>/.ssh/authorized_keys`, rejecting symlinks along that chain and honouring `from=`, `command=`, `no-pty`, `no-port-forwarding`, and `restrict`.
- After login, the session process logs the login, updates lastlog, calls `fe_ulib::process::setuid(uid, gid)` and verifies both effective IDs before spawning shells, commands, forwarding sockets, or `sftp-server`.
- Session I/O runs in a single non-blocking `fe_ulib::poll::poll` loop with bounded channel output (`512 KiB` SSH output cap) and explicit flow control (`Server::consumed` called only after bytes are written to child descriptors or forwarded sockets). Only outbound `-L` connects run on a short-lived helper thread signalling a wake pipe.
- `sftp-server` runs an unbuffered non-blocking poll loop directly over standard input and output descriptors, supporting pipelined requests in flight, SFTP v3 core operations, and the `posix-rename@openssh.com`, `statvfs@openssh.com`, `fstatvfs@openssh.com`, `fsync@openssh.com`, `hardlink@openssh.com`, and `limits@openssh.com` extensions. Open file handles record canonical path, device, and inode at `OPEN` time and re-verify `symlink_metadata` before path-based `FSETSTAT` or `fstatvfs` to prevent symlink-swap TOCTOU races.

## Verification

Verified on the Linux host against OpenSSH 9.2p1 (`ssh`, `sftp`, `scp`, `ssh-keygen`) and cross-compiled for bare-metal AArch64:
- `cargo fmt --check -p sshd`: clean.
- `cargo test -p sshd`: 19 unit tests and 13 OpenSSH integration tests passed (32 passed, 0 failed).
- `cargo clippy -p sshd --tests -- -D warnings`: clean.
- `cargo build -p sshd --release --target aarch64-unknown-none`: both `sshd` and `sftp-server` compile and link cleanly.
- `cargo clippy -p sshd --target aarch64-unknown-none -- -D warnings`: clean.

Measured host integration coverage in `user/sshd/tests/integration.rs`:
- `sshd --test` accepts valid configs and rejects `permit_root_login = yes`, `allowed_users = ... root`, and unknown options.
- First start generates `/etc/ssh/host_ed25519` with mode `0600` and writes its `SHA256:` fingerprint and listening address to `/var/log/auth.log`.
- Public-key and password login, wrong password rejection, unconditional root login refusal, `allowed_users` filtering, `max_auth_tries`, strict `authorized_keys` permissions, `from=` IP filtering, and forced `command=` with `SSH_ORIGINAL_COMMAND`.
- `exec` stdout, stderr, non-zero exit codes, `SSH_CONNECTION`/`SSH_CLIENT`, and bidirectional stdin/stdout EOF propagation.
- Interactive PTY shell via `python3 -I` `pty`, verifying `TERM`, `SSH_TTY`, initial `stty size`, `SIGWINCH` window resize, Ctrl-C signal delivery, and exit code propagation.
- SFTP batch (`mkdir`, `put`, `ls -la`, `rename`, `ln -s`, `ln`, `chmod`, `df`, `get`, `rm`, `rmdir`) and `scp` uploads and downloads with SHA-256 verification.
- Bidirectional 200 MiB `scp` transfer verified by SHA-256 at 85.5 MiB/s upload (2.34 s) and 89.3 MiB/s download (2.24 s) on loopback.
- Local (`-L`) and remote (`-R`) TCP forwarding roundtrips, plus refusal when `allow_forwarding = no`.
- Five parallel sessions, `max_startups_per_addr` enforcement, `login_grace_time` disconnect of idle unauthenticated peers, and orphan process cleanup when a client is killed with `SIGKILL`.

## Known gaps

* Not yet tested inside QEMU or on a physical Raspberry Pi 4 running the Ferrite kernel and `user/sh`. On-board handshake latency and transfer speed remain unmeasured.
* Host integration tests ran with `--no-switch-user` against OpenSSH 9.2p1 installed in the build environment rather than OpenSSH 10.6, `sshfs`, or graphical SFTP clients. Real `setuid`/`setgid` privilege drop is wired and checked against `getuid()`/`getgid()` but needs root-mode verification on the booted Ferrite system.
* `FSETSTAT` and `fstatvfs` in `sftp-server` use path-based `fe_ulib::fs` operations guarded by `(dev, ino)` verification because `fe_ulib::fs` does not yet expose descriptor-based `fchmod`/`fchown`/`futimens`/`fstatfs`. If a file is unlinked while still open, handle-based metadata updates on that unlinked file fail safely instead of following a new path.
