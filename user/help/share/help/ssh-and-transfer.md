# SSH & File Transfer

Ferrite OS includes `sshd`, a pure-Rust SSH-2 server with built-in SFTP support (`sftp-server`), listening on TCP port `22`.

## Connecting from Another Computer

Use your username and either the board's IP address or its mDNS name (`<hostname>.local`, default `ferrite.local`):

```
ssh alex@ferrite.local
```

Verify the server's Ed25519 host key fingerprint on your first connection.

## Setting Up Key-Based Login

Add your public key (`ssh-ed25519`, `ssh-rsa`, or `ecdsa-sha2-nistp256`) either through **Settings -> Users -> Authorized SSH Keys** or by appending it to `~/.ssh/authorized_keys`:

```
mkdir -p ~/.ssh
chmod 700 ~/.ssh
chmod 600 ~/.ssh/authorized_keys
```

## Copying Files with SFTP and SCP

Transfer files securely over SSH from another machine:

```
sftp alex@ferrite.local
scp notes.txt alex@ferrite.local:~/Documents/
scp alex@ferrite.local:~/Pictures/shot.png .
```

## Checking or Configuring `sshd`

- Configuration lives in `/etc/sshd.conf`.
- Check configuration syntax with `sudo sshd -t`.
- Check daemon status with `service sshd status` or toggle SSH access in **Settings -> Remote Access**.
- Direct `root` SSH login is disabled by design; sign in as a regular account in the `admin` group and use `sudo`.
