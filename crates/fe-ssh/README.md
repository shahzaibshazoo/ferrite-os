# fe-ssh

The server side of the SSH 2 protocol. It does no input or output of its own: bytes from the socket go in,
bytes for the socket come out, and everything the application has to decide or do is reported as an event.
`no_std` with `alloc`, no `unsafe` code.

## What is supported

| part | algorithms and features |
|---|---|
| key exchange | `mlkem768x25519-sha256`, `curve25519-sha256`, `curve25519-sha256@libssh.org`, strict key exchange |
| host key | `ssh-ed25519` |
| ciphers | `chacha20-poly1305@openssh.com`, `aes256-gcm@openssh.com`, `aes128-gcm@openssh.com`, `aes256-ctr` with `hmac-sha2-256-etm@openssh.com` |
| transport | rekeying from either side, after 1 GiB and after one hour, `ext-info`, `ping@openssh.com` |
| login | `none`, password, public keys of type `ssh-ed25519`, `ecdsa-sha2-nistp256`, `rsa-sha2-256` and `rsa-sha2-512` |
| channels | session (terminal, environment, shell, command, subsystem, window size, signals, exit status), `ssh -L`, `ssh -R`, keepalive |
| keys | OpenSSH private key files without passphrase, public key lines, SHA256 fingerprints, `authorized_keys` |

Not supported: compression, agent and X11 forwarding, keyboard-interactive login, certificates, encrypted
private key files, Unix socket forwarding. SFTP is not part of this crate: it arrives as a subsystem request
and the application serves it over the channel.

## Using it

```rust
let host_key = HostKey::from_openssh(&text)?;
let mut server = Server::new(Config::default(), kernel_random, host_key);

loop {
    // Write first: a new server already has something to say.
    socket.write_all(&server.take_output())?;
    if server.is_closed() {
        break;
    }
    let n = socket.read(&mut buffer)?; // or wait for the socket and the programs
    if n == 0 {
        break;
    }
    let _ = server.input(&buffer[..n]); // on error the output holds the last message

    while let Some(event) = server.poll_event() {
        match event {
            Event::Auth(request) => { /* accept_auth or reject_auth */ }
            Event::Start { channel, program, .. } => { /* spawn, then accept_request */ }
            Event::Data { channel, data } => { /* write to the program, then consumed */ }
            _ => {}
        }
    }
    // Move program output with send_data as far as it fits.
}
```

`examples/host_server.rs` is a complete application for the development machine.

## Duties of the application

- **Randomness.** `Random` must deliver cryptographically secure bytes and cannot report failure.
- **Time.** Call `tick` about once a second or keys are only renewed by volume. Drop connections where
  `is_authenticated` is still false after a time limit. Delay `reject_auth` for a wrong password.
- **Logins.** Compare passwords in constant time and do the same work for unknown users. Root login and empty
  passwords are the application's policy. A public key event with `signed: false` is only a question. Pass the
  restrictions of `authorized_keys` to `accept_auth_restricted` for the signed attempt.
- **Flow control.** Call `consumed` for data that has been used. `send_data` may take less than offered, keep
  the rest and try again after the next `input` or `take_output`. Send end of file only after all of it.
- **Untrusted values.** Commands, environment variables, terminal sizes and forward targets come from the
  client. Check them before use. Decide which forward addresses may be listened on.

## Limits

| what | limit |
|---|---|
| packet length | 256 KiB |
| data per channel message | 32 KiB |
| receive window per channel | 1 MiB, set with `Config::window` |
| channels | 32, set with `Config::max_channels` |
| listening forwards | 16 |
| unprocessed input | 4 MiB |
| output not yet taken | channel data stops at 1 MiB, the connection fails at 8 MiB |
| messages held back during a key exchange | 1 MiB |
| unanswered requests per channel | 32 |
| environment variables per session | 64 of at most 4 KiB |
| login attempts | 6 failures, set with `Config::max_auth_tries` |
| RSA keys | 2048 to 8192 bits |

Worst case memory per connection is roughly the input, output and held back limits plus what the application
has not yet consumed, which is at most channels times window. Lower `window` and `max_channels` on a small
machine.

## Tests

`cargo test -p fe-ssh` runs known answer tests for the packet ciphers and key derivation, a small client that
talks to the server through memory, and tests with cut off and damaged input.

`examples/openssh_test.sh` checks the example server against the OpenSSH client of the machine. It uses its
own temporary keys and `known_hosts` and never touches the user's SSH files.

```sh
source env.sh <name>
cargo build --release -p fe-ssh --example host_server
bash crates/fe-ssh/examples/openssh_test.sh
```
