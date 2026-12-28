# fe-ssh, the SSH 2 server protocol

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-ssh`, `tools are allowed under crates/fe-ssh/examples`

## Task

A complete server side implementation of the SSH 2 protocol without any input or output of its own: bytes in, bytes out, events up. no_std with alloc. Cryptography only from the approved pure Rust crates in their current versions. The laptop has OpenSSH 10.6 as the reference client.
- Transport (RFC 4253): version exchange, algorithm negotiation, key exchange mlkem768x25519-sha256 (so that current OpenSSH does not warn), curve25519-sha256 and curve25519-sha256@libssh.org, host key ssh-ed25519, ciphers chacha20-poly1305@openssh.com, aes256-gcm@openssh.com, aes128-gcm@openssh.com and aes256-ctr with hmac-sha2-256-etm@openssh.com, compression none, strict key exchange (kex-strict-s-v00@openssh.com), ext-info with server-sig-algs, rekeying started by either side and after 1 GiB or one hour, ignore, debug, disconnect, unimplemented, ping@openssh.com.
- Authentication (RFC 4252): none, password, publickey with ssh-ed25519, ecdsa-sha2-nistp256, rsa-sha2-256 and rsa-sha2-512 (minimum 2048 bit), banner. The library asks the application through events (is this key acceptable, is this password right) and verifies signatures itself. Limit the number of attempts, do not reveal which user names exist.
- Connection (RFC 4254): several channels, session with pty-req, env, shell, exec, subsystem, window-change, signal, exit-status, exit-signal, eof, close, correct flow control in both directions, direct-tcpip for ssh -L, tcpip-forward with forwarded-tcpip for ssh -R, keepalive@openssh.com.
- Host key and authorized_keys handling: generate an Ed25519 key from given random bytes, read and write the unencrypted OpenSSH private key format, public key lines, SHA256 fingerprints, parse authorized_keys including options (honour from=, command=, no-pty, no-port-forwarding, restrict, ignore a line with unknown options).
- Hostile input: limit packet size to 256 KiB, limit buffered data and channels, no panics, constant time comparison of authentication tags, secrets wiped after use. A client that has not logged in within a set time is dropped by the application, give it the state it needs.
- Interface suggestion: Server::new(config, rng, host_key), input(&[u8]) -> Result, poll_event() -> Option<Event>, take_output(), and methods to accept or refuse, send channel data (returns how much fitted into the window), window space, exit status, close.
Tests: known answer tests for the packet ciphers and key derivation, a small client in the tests that talks to the server through memory, random corruption of the stream never panics, truncated input at every byte position. Then examples/host_server.rs: a std program for the laptop that listens on 127.0.0.1 on a free port and runs commands with /bin/sh. Use it with the real OpenSSH client: password through SSH_ASKPASS with SSH_ASKPASS_REQUIRE=force, a public key generated for the test, each cipher and each key exchange one by one with -o Ciphers and -o KexAlgorithms, exec with exit codes, 100 MB through cat in both directions with checksum comparison, ssh -L forwarding, two channels on one connection with ControlMaster, and rekeying with -o RekeyLimit=1M. Always use -F /dev/null, a temporary known_hosts file and a temporary key, never the user's own SSH files. Stop the server when you are done.

## Notes for users of this module

Main API:
- `Server::new(Config, impl Random + 'static, HostKey)`. `Random` is any `FnMut(&mut [u8]) + Send` and must be cryptographically secure.
- `input(&[u8]) -> Result<(), Error>`, `poll_event() -> Option<Event>`, `take_output() -> Vec<u8>` (or `output()` plus `advance_output(n)`), `is_closed()`, `disconnect(msg)`.
- Login: `accept_auth()`, `accept_auth_restricted(Restrictions)`, `reject_auth()`, `is_authenticated()`, `user()`.
- Channels: `send_data`/`send_stderr(id, &[u8]) -> Result<usize>`, `send_space(id)`, `consumed(id, n)`, `send_eof`, `exit_status`, `exit_signal`, `close_channel`, `accept_request`/`refuse_request` (PtyRequest, Start).
- Forwarding: `accept_channel`/`reject_channel` (DirectTcpip), `accept_forward(port)`/`refuse_forward()`, `open_forwarded(address, port, origin, origin_port)`.
- `tick(seconds)`, `send_keepalive()`, `unanswered_keepalives()`.
- Keys: `HostKey::{generate, from_openssh, to_openssh, public}`, `PublicKey::{from_line, to_line, fingerprint}`, `AuthorizedKeys::parse(text).find(&key, Option<IpAddr>)`.

Pitfalls for sshd:
- Write `take_output()` before the first read, the server speaks first.
- Drain `poll_event` after each input. Input pauses while `Event::Auth` is unanswered.
- `PublicKey { signed: false }` is only a question. Pass the restrictions again for the signed attempt.
- `send_data` can accept 0 bytes (window full, key exchange, output not taken). Keep the rest, send EOF only after all of it.
- Call `consumed` or the client stalls.
- The application enforces the login timeout, password delay, root login off, constant time password check, forward address policy and env allow list.
- Call `tick` about once a second, or hourly rekeying never happens.
- SFTP arrives as `Program::Subsystem("sftp")`, sshd implements it.
- A restriction's forced command already replaces the program in `Event::Start`.

`examples/host_server.rs` is a working model of the loop, including back pressure and both forwarding directions.

## Known gaps

* Not run on Ferrite, in QEMU or on a Raspberry Pi 4. Throughput and handshake time on the Pi are unknown. The laptop timings say nothing about it, because AES and SHA-2 are software only on the Pi.
* The host example has no terminal, so interactive shells with a PTY, window-change and Ctrl-C were tested only with the in-memory client, never with OpenSSH.
* Also only tested in memory or by unit tests, not with OpenSSH: env variables, client signals, from= in authorized_keys, server keepalives, cancel-tcpip-forward, banner display.
* Rekeying after one hour was tested with a fake clock, the 1 GiB limit only with a lowered limit.
* Only OpenSSH 10.6 was used as a real client. PuTTY, libssh, Dropbear and older OpenSSH are untested.
* The in-memory test client reimplements key exchange and key derivation but shares the packet cipher code with the server. The ciphers are covered by vectors from Python cryptography and by OpenSSH interop.
* Corruption tests use a fixed-seed random mutator, not coverage-guided fuzzing.
* Timing side channels were not measured.
* Passwords and key material are wiped, but channel data buffers are not, and compilers may leave stack copies of secrets.
* Not implemented: compression, agent and X11 forwarding, keyboard-interactive, certificates, passphrase-protected key files, Unix socket forwarding.
* Worst case buffering per connection at default settings is about 45 MiB (32 channels x 1 MiB window plus input and output limits). sshd may want a smaller Config::window and max_channels.

## Remarks on the contract

* Softfloat target only: rustc reports future incompatibility in aes 0.9.4, polyval 0.7.3 and sha2 0.11.3 (enabling neon on a softfloat target will become a hard error). The kernel does not need fe-ssh, so it should not be linked into the kernel.
* The rsa 0.10.0 crate has a published timing advisory for private key operations. fe-ssh only verifies RSA signatures, so it does not apply here, but an audit tool will flag it.

## Remarks of the review

* Not run on Ferrite, in QEMU or on a Raspberry Pi 4, so throughput and handshake time on the Cortex-A72 are unknown. AES and SHA-256 are software only there. user/sshd was still a 9 line stub when I looked.
* Client signal requests are tested only with the in-memory client, because OpenSSH does not send them.
* Window change was checked to reach the application from OpenSSH, but the example cannot resize its script(1) terminal.
* The one hour rekey was tested only with a fake clock.
* The paramiko failure during renegotiation is attributed to paramiko's own race, but that is not proven. paramiko is not part of the test script.
* Fuzzing was random and not coverage guided. Timing side channels were not measured. Channel data buffers are not wiped.
* Worst case buffering at default settings is still about 45 MiB per connection. sshd should lower Config::window and max_channels and cap the number of connections.
* Not implemented, as before: compression, agent and X11 forwarding, keyboard-interactive, certificates, passphrase protected key files, Unix socket forwarding, aes128-ctr and aes192-ctr.
* For the integrator: no public function changed. Behaviour changes are rekey_seconds = 0 meaning never, and from= lists with a forbidding host name now allowing nobody. sshd must write the host key atomically with mode 600 (noted in the README). The ctr feature change does not add a crate.
