//! Damaged and malicious input. Nothing here may panic, hang or grow without
//! bound.

use alloc::vec::Vec;

use super::client::*;
use crate::msg;
use crate::wire::Put;
use crate::{AuthMethod, Config, Event, Server};

/// A small repeatable generator, xorshift64.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// An application that says yes to everything.
fn answer(server: &mut Server) -> Vec<&'static str> {
    let mut seen = Vec::new();
    while let Some(event) = server.poll_event() {
        seen.push(match event {
            Event::Auth(request) => {
                match request.method {
                    AuthMethod::Password(p) if p.expose() == b"secret" => {
                        let _ = server.accept_auth();
                    }
                    AuthMethod::PublicKey { .. } => {
                        let _ = server.accept_auth();
                    }
                    _ => {
                        let _ = server.reject_auth();
                    }
                }
                "auth"
            }
            Event::PtyRequest { channel, .. } => {
                let _ = server.accept_request(channel);
                "pty"
            }
            Event::Start { channel, .. } => {
                let _ = server.accept_request(channel);
                let _ = server.send_data(channel, b"output");
                "start"
            }
            Event::Data { channel, data } => {
                let _ = server.consumed(channel, data.len());
                let _ = server.send_data(channel, &data);
                "data"
            }
            Event::DirectTcpip { channel, .. } => {
                let _ = server.accept_channel(channel);
                "direct"
            }
            Event::ForwardRequest { address, port } => {
                let _ = server.accept_forward(port.max(1024));
                let _ = server.open_forwarded(&address, port.max(1024), "1.2.3.4", 5);
                "forward"
            }
            Event::Eof { channel } => {
                let _ = server.exit_status(channel, 0);
                let _ = server.close_channel(channel);
                "eof"
            }
            Event::Disconnected { .. } => "disconnected",
            _ => "other",
        });
    }
    seen
}

fn fresh_server() -> Server {
    Server::new(Config::default(), rng(1), host_key())
}

/// The bytes a client sends during a whole session. The server's randomness is
/// repeatable, so a new server accepts the same bytes again.
fn recorded_session() -> Vec<u8> {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    let blob = user_blob();
    let query = client.publickey_message("ferris", "ssh-ed25519", &blob, None);
    client.send(&query);
    client.events.clear();
    client.server.reject_auth().unwrap();
    client.collect();
    client.send_password("ferris", "secret");
    client.events.clear();
    client.server.accept_auth().unwrap();
    client.collect();
    client.drain();
    let id = client.open_session(0, 100_000, 30_000);
    client.send(&Client::exec(id, "cat"));
    client.events.clear();
    client.server.accept_request(id).unwrap();
    client.collect();
    client.send(&Client::data(id, b"some bytes"));
    client.send(&Client::simple(msg::CHANNEL_EOF, id));
    client.send(&Client::simple(msg::CHANNEL_CLOSE, id));
    client.sent
}

/// Feeds a stream in pieces of up to `piece` bytes and returns what happened.
fn replay(stream: &[u8], piece: usize) -> (Server, Vec<&'static str>) {
    let mut server = fresh_server();
    let mut seen = Vec::new();
    for chunk in stream.chunks(piece) {
        let _ = server.input(chunk);
        seen.extend(answer(&mut server));
        server.take_output();
    }
    (server, seen)
}

#[test]
fn the_recording_replays_in_pieces_of_any_size() {
    let stream = recorded_session();
    for piece in [1, 2, 3, 7, 64, 1000, stream.len()] {
        let (server, seen) = replay(&stream, piece);
        assert_eq!(server.error(), None, "{piece}");
        assert!(server.is_authenticated(), "{piece}");
        for expected in ["auth", "other", "start", "data", "eof"] {
            assert!(seen.contains(&expected), "{piece} {expected} {seen:?}");
        }
        assert_eq!(server.channel_count(), 0);
    }
}

#[test]
fn input_cut_off_at_every_position() {
    let stream = recorded_session();
    for cut in 0..stream.len() {
        let (server, _) = replay(&stream[..cut], 4096);
        // A shorter stream is never an error, the rest may still come.
        assert_eq!(server.error(), None, "{cut}");
    }
}

#[test]
fn random_damage_to_the_stream() {
    let stream = recorded_session();
    let mut dice = Dice(0x1234_5678_9abc_def1);
    let mut disconnected = 0;
    for _ in 0..1500 {
        let mut bad = stream.clone();
        for _ in 0..1 + dice.below(3) {
            let at = dice.below(bad.len());
            match dice.below(6) {
                0 => bad[at] ^= 1 << dice.below(8),
                1 => bad[at] = dice.next() as u8,
                2 => {
                    bad.remove(at);
                }
                3 => bad.insert(at, dice.next() as u8),
                4 => bad.truncate(at + 1),
                _ => {
                    let value = [0, 1, 0x7fff_ffff, 0xffff_ffff, 262_144][dice.below(5)];
                    let end = (at + 4).min(bad.len());
                    bad[at..end].copy_from_slice(&u32::to_be_bytes(value)[..end - at]);
                }
            }
        }
        let (server, _) = replay(&bad, 1 + dice.below(500));
        disconnected += usize::from(server.is_closed());
    }
    assert!(disconnected > 500, "{disconnected}");
}

#[test]
fn pure_noise() {
    let mut dice = Dice(99);
    for round in 0..600 {
        let mut server = fresh_server();
        if round % 2 == 0 {
            server.input(b"SSH-2.0-noise\r\n").unwrap();
        }
        for _ in 0..4 {
            let noise: Vec<u8> = (0..dice.below(200)).map(|_| dice.next() as u8).collect();
            let _ = server.input(&noise);
            answer(&mut server);
        }
    }
}

/// Well formed messages of every kind the server reads.
fn corpus() -> Vec<Vec<u8>> {
    let channel = crate::ChannelId(0);
    let mut list = Vec::new();
    let mut push = |m: Vec<u8>| list.push(m);

    push(Client::open_message("session", 1, 1000, 100));
    let mut open = Client::open_message("direct-tcpip", 2, 1000, 100);
    open.put_string("host");
    open.put_u32(80);
    open.put_string("orig");
    open.put_u32(1);
    push(open);
    let mut pty = Client::request(channel, "pty-req", true);
    pty.put_string("xterm");
    pty.put_bytes(&[0; 16]);
    pty.put_string([1, 0, 0, 0, 1, 0]);
    push(pty);
    let mut env = Client::request(channel, "env", true);
    env.put_string("A");
    env.put_string("B");
    push(env);
    push(Client::exec(channel, "command"));
    push(Client::request(channel, "shell", true));
    let mut subsystem = Client::request(channel, "subsystem", true);
    subsystem.put_string("sftp");
    push(subsystem);
    let mut change = Client::request(channel, "window-change", false);
    change.put_bytes(&[0; 16]);
    push(change);
    push(Client::data(channel, b"data"));
    let mut extended = Client::simple(msg::CHANNEL_EXTENDED_DATA, channel);
    extended.put_u32(1);
    extended.put_string("err");
    push(extended);
    let mut adjust = Client::simple(msg::CHANNEL_WINDOW_ADJUST, channel);
    adjust.put_u32(100);
    push(adjust);
    push(Client::simple(msg::CHANNEL_EOF, channel));
    push(Client::simple(msg::CHANNEL_CLOSE, channel));
    push(Client::simple(msg::CHANNEL_SUCCESS, channel));
    let mut confirm = Client::simple(msg::CHANNEL_OPEN_CONFIRMATION, crate::ChannelId(1));
    confirm.put_bytes(&[0, 0, 0, 7, 0, 0, 1, 0, 0, 0, 1, 0]);
    push(confirm);
    for (name, body) in [
        ("tcpip-forward", true),
        ("cancel-tcpip-forward", true),
        ("keepalive@openssh.com", false),
        ("no-more-sessions@openssh.com", false),
    ] {
        let mut global = alloc::vec![msg::GLOBAL_REQUEST];
        global.put_string(name);
        global.put_bool(true);
        if body {
            global.put_string("localhost");
            global.put_u32(0);
        }
        push(global);
    }
    let mut ping = alloc::vec![msg::PING];
    ping.put_string("x");
    push(ping);
    let mut bye = alloc::vec![msg::DISCONNECT];
    bye.put_u32(1);
    bye.put_string("bye");
    bye.put_string("");
    push(bye);
    push(alloc::vec![msg::KEXINIT]);
    push(alloc::vec![msg::NEWKEYS]);
    list
}

fn mutate(message: &mut Vec<u8>, dice: &mut Dice) {
    // Keep the message number most of the time, the fields are of interest.
    let first = usize::from(dice.below(8) != 0 && message.len() > 1);
    let at = first + dice.below(message.len() - first);
    match dice.below(5) {
        0 => message[at] ^= 1 << dice.below(8),
        1 => message.truncate(at.max(1)),
        2 => message.insert(at, dice.next() as u8),
        3 => {
            let value = [0, 1, 0x8000_0000, 0xffff_ffff, 33_000][dice.below(5)];
            let end = (at + 4).min(message.len());
            message[at..end].copy_from_slice(&u32::to_be_bytes(value)[..end - at]);
        }
        _ => message[at] = dice.next() as u8,
    }
}

/// Damage inside correctly protected packets reaches the parsers behind the
/// cipher, which random damage to the stream never does.
#[test]
fn damaged_messages_after_login() {
    let corpus = corpus();
    let mut dice = Dice(0xfeed_beef_1234_5677);
    for _ in 0..1200 {
        let mut client = Client::new(Config::default());
        client.login();
        client.open_session(0, 1000, 100);
        for _ in 0..30 {
            if client.server.is_closed() {
                break;
            }
            let mut message = corpus[dice.below(corpus.len())].clone();
            if dice.below(2) == 0 {
                mutate(&mut message, &mut dice);
            }
            let packet = client.packet(&message);
            let _ = client.server.input(&packet);
            answer(&mut client.server);
            client.server.take_output();
        }
    }
}

#[test]
fn damaged_messages_before_login() {
    let mut dice = Dice(7);
    for _ in 0..1500 {
        let mut client = Client::new(Config::default());
        client.handshake();
        client.request_userauth();
        let blob = user_blob();
        let messages = [
            Client::auth_request("ferris", "none"),
            {
                let mut m = Client::auth_request("ferris", "password");
                m.put_bool(false);
                m.put_string("secret");
                m
            },
            client.publickey_message("ferris", "ssh-ed25519", &blob, Some(&user_sign)),
            client.publickey_message("ferris", "rsa-sha2-256", &blob, None),
        ];
        let mut message = messages[dice.below(messages.len())].clone();
        mutate(&mut message, &mut dice);
        let packet = client.packet(&message);
        let _ = client.server.input(&packet);
        answer(&mut client.server);
    }
}

#[test]
fn damaged_key_exchange_messages() {
    let mut dice = Dice(5);
    for _ in 0..600 {
        let mut client = Client::new(Config::default());
        client.offer.kex = crate::kex::KexAlg::ALL[dice.below(3)];
        client.start();
        let mut kexinit = client.kexinit();
        if dice.below(2) == 0 {
            mutate(&mut kexinit, &mut dice);
        }
        client.send(&kexinit);
        let mut init = client.kex_init_message();
        mutate(&mut init, &mut dice);
        client.send(&init);
    }
}

#[test]
fn floods_stay_bounded() {
    // Channel requests that wait for an answer.
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1000, 100);
    let mut pty = Client::request(id, "pty-req", true);
    pty.put_string("x");
    pty.put_bytes(&[0; 16]);
    pty.put_string("");
    client.send(&pty);
    for _ in 0..200 {
        client.send(&Client::request(id, "unknown", true));
    }
    assert!(client.server.is_closed());

    // Pings during a key exchange that the client does not finish. They are
    // held back up to a limit.
    let mut client = Client::new(Config::default());
    client.login();
    client.server.start_rekey();
    let mut ping = alloc::vec![msg::PING];
    ping.put_string(alloc::vec![0; 30_000]);
    for _ in 0..100 {
        client.send(&ping);
    }
    assert_eq!(client.server.error(), Some(crate::Error::Overflow));

    // A client that sends while the application does not look.
    let mut server = fresh_server();
    server.input(b"SSH-2.0-x\r\n").unwrap();
    let block = alloc::vec![0; 3 * 1024 * 1024];
    let first = server.input(&block);
    assert!(first.is_err() || server.input(&block).is_err());

    // Valid packets behind an event that nobody takes.
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1000, 100);
    let first = client.packet(&Client::data(id, b"waiting"));
    client.server.input(&first).unwrap();
    let mut ignore = alloc::vec![msg::IGNORE];
    ignore.put_string(alloc::vec![0; 30_000]);
    let mut result = Ok(());
    for _ in 0..200 {
        let packet = client.packet(&ignore);
        result = client.server.input(&packet);
        if result.is_err() {
            break;
        }
    }
    assert_eq!(result, Err(crate::Error::Overflow));

    // Output that is never taken.
    let mut client = Client::new(Config::default());
    client.login();
    let mut ping = alloc::vec![msg::PING];
    ping.put_string(alloc::vec![0; 30_000]);
    for _ in 0..400 {
        let packet = client.packet(&ping);
        if client.server.input(&packet).is_err() {
            break;
        }
    }
    assert_eq!(client.server.error(), Some(crate::Error::Overflow));
    assert!(client.server.output().len() < 9 * 1024 * 1024);
}
