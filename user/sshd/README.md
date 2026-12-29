# sshd

SSH 2 server (`sshd`) and SFTP version 3 subsystem (`sftp-server`) for Ferrite OS.

## Binaries

- `sshd`: master TCP listener (`/etc/sshd.conf`, default port 22) that enforces
  connection limits and spawns one `sshd --session` process per accepted
  connection. Supports `--test` to validate configuration and `--help` for usage.
- `sftp-server`: standalone SFTP version 3 program invoked as the `sftp`
  subsystem, supporting `posix-rename@openssh.com`, `statvfs@openssh.com`,
  `fstatvfs@openssh.com`, `fsync@openssh.com`, `hardlink@openssh.com` and
  `limits@openssh.com`.

## Configuration (`/etc/sshd.conf`)

Plain `key = value` format with `#` comments:

```text
port = 22
listen_address = 0.0.0.0
host_key = /etc/ssh/host_ed25519
password_auth = yes
publickey_auth = yes
allowed_users = alice bob
allow_forwarding = yes
gateway_ports = no
max_startups = 10
max_startups_per_addr = 3
max_connections = 64
login_grace_time = 60
max_auth_tries = 6
client_alive_interval = 60
client_alive_count_max = 3
idle_timeout = 0
sftp_server = /bin/sftp-server
```

Root login is always refused regardless of configuration.

## Host testing

```sh
cargo test -p sshd
```

For manual testing on a Linux host as an unprivileged user:

```sh
sshd --listen 127.0.0.1 --port 0 --port-file /tmp/sshd.port \
    --root /tmp/test-root --no-switch-user
```

## Limits

- IPv4 only (matching `fe-ulib::net`).
- Agent forwarding, X11 forwarding and compression are not implemented.
- Host key format is unencrypted OpenSSH Ed25519 (`0600`).
