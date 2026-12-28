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

One connection that gives every byte back on every channel:

```rust,no_run
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;

use fe_ssh::{AuthMethod, ChannelId, Config, Event, HostKey, Server};

fn echo(mut socket: TcpStream, host_key: HostKey, password: &[u8]) -> std::io::Result<()> {
    let mut source = std::fs::File::open("/dev/urandom")?;
    let random = move |out: &mut [u8]| source.read_exact(out).expect("/dev/urandom");
    let mut server = Server::new(Config::default(), random, host_key);
    // Per channel: bytes still to send, and whether the client has finished.
    let mut channels: HashMap<ChannelId, (Vec<u8>, bool)> = HashMap::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        // Send what fits and write it, for as long as that makes room for more.
        // The first turn writes the greeting.
        let mut progress = true;
        while progress {
            progress = false;
            channels.retain(|&channel, (waiting, finished)| {
                let sent = server.send_data(channel, waiting).unwrap_or(0);
                waiting.drain(..sent);
                // The client may send that much again.
                let _ = server.consumed(channel, sent);
                progress |= sent > 0;
                if *finished && waiting.is_empty() {
                    let _ = server.exit_status(channel, 0);
                    let _ = server.send_eof(channel);
                    let _ = server.close_channel(channel);
                    return false;
                }
                true
            });
            socket.write_all(&server.take_output())?;
        }
        if server.is_closed() {
            return Ok(());
        }

        let n = socket.read(&mut buffer)?;
        if n == 0 {
            return Ok(());
        }
        // After an error the output holds the last message.
        let _ = server.input(&buffer[..n]);
        while let Some(event) = server.poll_event() {
            match event {
                Event::Auth(request) => {
                    // A real server compares in constant time and knows its users.
                    let right = matches!(
                        &request.method,
                        AuthMethod::Password(given) if given.expose() == password
                    );
                    let _ = if right {
                        server.accept_auth()
                    } else {
                        server.reject_auth()
                    };
                }
                Event::Start { channel, .. } => {
                    let _ = server.accept_request(channel);
                }
                Event::Data { channel, data } => {
                    channels.entry(channel).or_default().0.extend(data);
                }
                Event::Eof { channel } => channels.entry(channel).or_default().1 = true,
                Event::Closed { channel } => {
                    channels.remove(&channel);
                }
                _ => {}
            }
        }
    }
}
```

A server that runs programs has more than one thing to wait for. `examples/host_server.rs` is a complete
application of that kind for the development machine.

## Duties of the application

- **Randomness.** `Random` must deliver cryptographically secure bytes and cannot report failure.
- **Host key.** Store what `HostKey::to_openssh` returns readable for its owner only, and write it under another
  name first and then rename it, so that a power cut cannot leave half a key.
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
| requests waiting for a reply | 128 per channel, 128 global |
| environment variables per session | 64 of at most 4 KiB |
| login attempts | 6 failures, set with `Config::max_auth_tries` |
| RSA keys | 2048 to 8192 bits |

Worst case memory per connection is roughly the input, output and held back limits plus what the application
has not yet consumed, which is at most channels times window. Lower `window` and `max_channels` on a small
machine.

## Tests

`cargo test -p fe-ssh` runs known answer tests for the packet ciphers and key derivation, a small client that
talks to the server through memory, tests with cut off and damaged input, and compiles the example above.

`examples/openssh_test.sh` checks the example server against the OpenSSH client of the machine, and against
PuTTY when `plink` is installed. It uses its own temporary keys and `known_hosts` and never touches the user's
SSH files. It needs `python3`, and `script` from util-linux for the terminal checks.

```sh
source env.sh <name>
cargo build --release -p fe-ssh --example host_server
bash crates/fe-ssh/examples/openssh_test.sh
```
