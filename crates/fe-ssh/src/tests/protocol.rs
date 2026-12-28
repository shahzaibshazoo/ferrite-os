//! Behaviour of the protocol.

use alloc::format;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;

use super::client::*;
use crate::cipher::CipherAlg;
use crate::kex::KexAlg;
use crate::msg;
use crate::wire::{Put, Reader};
use crate::{
    AuthMethod, ChannelId, Config, Error, Event, Program, PtyRequest, Restrictions, WindowSize,
};

/// The reason code of a `DISCONNECT` among the waiting messages.
fn disconnect_reason(client: &mut Client) -> u32 {
    let messages = client.drain();
    let last = messages.last().expect("no message");
    assert_eq!(last[0], msg::DISCONNECT);
    Reader::new(&last[1..]).u32().unwrap()
}

fn expect_failure(client: &mut Client, error: Error) {
    assert_eq!(client.server.error(), Some(error));
    assert!(client.server.is_closed());
    assert!(matches!(
        client.events.last(),
        Some(Event::Disconnected { .. })
    ));
}

/// Takes the next event.
fn event(client: &mut Client) -> Event {
    assert!(!client.events.is_empty(), "no event");
    client.events.remove(0)
}

/// Starts a command on a new session and accepts it.
fn start_exec(client: &mut Client, local: u32) -> ChannelId {
    let id = client.open_session(local, 1 << 20, 32768);
    client.send(&Client::exec(id, "cat"));
    assert!(matches!(event(client), Event::Start { .. }));
    client.server.accept_request(id).unwrap();
    client.collect();
    client.expect(msg::CHANNEL_SUCCESS);
    id
}

#[test]
fn a_session_with_every_kex_and_cipher() {
    for kex in KexAlg::ALL {
        for cipher in CipherAlg::ALL {
            let offer = Offer {
                kex,
                cipher,
                ..Offer::default()
            };
            let mut client = Client::with_offer(Config::default(), offer);
            client.login();
            let used = client.server.algorithms().unwrap();
            assert_eq!(used.key_exchange, kex.name());
            assert_eq!(used.cipher_in, cipher.name());
            assert!(used.strict);

            let id = start_exec(&mut client, 5);
            client.send(&Client::data(id, b"ping"));
            match event(&mut client) {
                Event::Data { channel, data } => assert_eq!((channel, data), (id, b"ping".into())),
                other => panic!("{other:?}"),
            }
            assert_eq!(client.server.send_data(id, b"pong"), Ok(4));
            assert_eq!(client.server.send_stderr(id, b"oops"), Ok(4));
            client.server.exit_status(id, 3).unwrap();
            client.server.send_eof(id).unwrap();
            client.server.close_channel(id).unwrap();
            assert_eq!(client.server.send_data(id, b"x"), Err(Error::ChannelState));
            client.collect();

            let data = client.expect(msg::CHANNEL_DATA);
            assert_eq!(data[1..], [0, 0, 0, 5, 0, 0, 0, 4, b'p', b'o', b'n', b'g']);
            let err = client.expect(msg::CHANNEL_EXTENDED_DATA);
            assert_eq!(
                err[1..],
                [0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 4, b'o', b'o', b'p', b's']
            );
            let status = client.expect(msg::CHANNEL_REQUEST);
            let mut r = Reader::new(&status[5..]);
            assert_eq!(r.string().unwrap(), b"exit-status");
            assert!(!r.boolean().unwrap());
            assert_eq!(r.u32().unwrap(), 3);
            client.expect(msg::CHANNEL_EOF);
            client.expect(msg::CHANNEL_CLOSE);

            client.send(&Client::simple(msg::CHANNEL_CLOSE, id));
            assert!(matches!(event(&mut client), Event::Closed { channel } if channel == id));
            assert_eq!(client.server.channel_count(), 0);
            assert_eq!(
                client.server.send_data(id, b"x"),
                Err(Error::UnknownChannel)
            );
            assert!(client.drain().is_empty(), "no second CLOSE");
        }
    }
}

#[test]
fn the_server_offers_what_it_should() {
    let mut client = Client::new(Config::default());
    client.start();
    assert_eq!(client.server_version, "SSH-2.0-Ferrite");
    client.send_kexinit();
    let init = client.kex_init_message();
    client.send(&init);
    client.finish_kex();
    let info = client.expect(msg::EXT_INFO);
    let mut r = Reader::new(&info[1..]);
    assert_eq!(r.u32(), Ok(2));
    assert_eq!(r.utf8(), Ok("server-sig-algs"));
    assert_eq!(
        r.utf8(),
        Ok("ssh-ed25519,ecdsa-sha2-nistp256,rsa-sha2-512,rsa-sha2-256")
    );
    assert_eq!(r.utf8(), Ok("ping@openssh.com"));
    assert_eq!(r.utf8(), Ok("0"));
}

#[test]
fn a_client_without_strict_kex_and_ext_info() {
    let offer = Offer {
        strict: false,
        ext_info: false,
        ..Offer::default()
    };
    let mut client = Client::with_offer(Config::default(), offer);
    client.start();
    // Harmless messages are allowed in the first exchange without strictness.
    client.send(&[msg::IGNORE, 0, 0, 0, 0]);
    client.send_kexinit();
    client.send(&[msg::DEBUG, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let init = client.kex_init_message();
    client.send(&init);
    client.finish_kex();
    client.request_userauth();
    client.send_password("ferris", "secret");
    client.accept(Restrictions::default());
    assert!(!client.server.algorithms().unwrap().strict);
    client.rekey();
    start_exec(&mut client, 0);
}

#[test]
fn strict_kex_refuses_injected_messages() {
    // Before KEXINIT.
    let mut client = Client::new(Config::default());
    client.start();
    client.send(&[msg::IGNORE, 0, 0, 0, 0]);
    client.send_kexinit();
    assert!(matches!(client.server.error(), Some(Error::Protocol(_))));

    // Between the messages of the exchange.
    for message in [msg::IGNORE, msg::DEBUG, msg::UNIMPLEMENTED] {
        let mut client = Client::new(Config::default());
        client.start();
        client.send_kexinit();
        client.send(&[message, 0, 0, 0, 0]);
        assert!(
            matches!(client.server.error(), Some(Error::Protocol(_))),
            "{message}"
        );
        assert_eq!(disconnect_reason(&mut client), 2);
    }

    // After the first exchange they are fine again.
    let mut client = Client::new(Config::default());
    client.login();
    client.send(&[msg::IGNORE, 0, 0, 0, 0]);
    assert!(!client.server.is_closed());
}

#[test]
fn a_guessed_packet_is_ignored() {
    let mut client = Client::new(Config::default());
    client.start();
    let mut kexinit = client.kexinit();
    // The curve25519 guess is wrong because the server prefers the hybrid.
    // The last five bytes are the flag and a reserved number.
    let flag = kexinit.len() - 5;
    kexinit[flag] = 1;
    client.set_kexinit(kexinit.clone());
    client.send(&kexinit);
    client.send(&[msg::KEX_INIT, 0, 0, 0, 1, 0]);
    assert!(!client.server.is_closed());
    let init = client.kex_init_message();
    client.send(&init);
    client.finish_kex();
}

#[test]
fn a_guess_with_another_message_number_is_ignored_once() {
    let mut client = Client::new(Config::default());
    client.start();
    let mut kexinit = client.kexinit();
    let flag = kexinit.len() - 5;
    kexinit[flag] = 1;
    client.set_kexinit(kexinit.clone());
    client.send(&kexinit);
    // 34 is what a guessed group exchange would start with.
    client.send(&[34, 0, 0, 8, 0]);
    assert!(!client.server.is_closed());
    let init = client.kex_init_message();
    client.send(&init);
    client.finish_kex();

    // Without a guess the same message is an error.
    let mut client = Client::new(Config::default());
    client.start();
    client.send_kexinit();
    client.send(&[34, 0, 0, 8, 0]);
    assert!(matches!(client.server.error(), Some(Error::Protocol(_))));
}

#[test]
fn names_with_control_characters_are_refused() {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    client.send_password("fer\nris", "secret");
    assert!(client.events.iter().all(|e| !matches!(e, Event::Auth(_))));
    assert_eq!(
        client.server.error(),
        Some(Error::Protocol("bad user name"))
    );

    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1000, 1000);
    let mut pty = Client::request(id, "pty-req", true);
    pty.put_string("vt\x00100");
    pty.put_bytes(&[0; 16]);
    pty.put_string("");
    client.send(&pty);
    client.expect(msg::CHANNEL_FAILURE);
    let mut open = Client::open_message("direct-tcpip", 1, 1000, 1000);
    open.put_string("evil\r\nhost");
    open.put_u32(80);
    open.put_string("127.0.0.1");
    open.put_u32(5000);
    client.send(&open);
    client.expect(msg::CHANNEL_OPEN_FAILURE);
    let mut forward = vec![msg::GLOBAL_REQUEST];
    forward.put_string("tcpip-forward");
    forward.put_bool(true);
    forward.put_string("a\0b");
    forward.put_u32(0);
    client.send(&forward);
    client.expect(msg::REQUEST_FAILURE);
    assert!(client.events.is_empty());
}

#[test]
fn zero_allowed_tries_still_means_one() {
    let mut client = Client::new(Config {
        max_auth_tries: 0,
        ..Config::default()
    });
    client.login();
    assert!(client.server.is_authenticated());
}

#[test]
fn messages_before_the_keys_are_refused() {
    for message in [
        &[msg::SERVICE_REQUEST, 0, 0, 0, 0][..],
        &[msg::NEWKEYS],
        &[msg::KEX_INIT, 0, 0, 0, 0],
        &[msg::CHANNEL_OPEN],
    ] {
        let mut client = Client::new(Config::default());
        client.start();
        client.send(message);
        assert!(client.server.is_closed(), "{message:?}");
    }
}

#[test]
fn version_lines() {
    for good in ["SSH-2.0-x\r\n", "SSH-2.0-OpenSSH_10.6p1 Debian-1\n"] {
        let mut client = Client::new(Config::default());
        client.raw(good.as_bytes());
        assert!(!client.server.is_closed(), "{good:?}");
        assert_eq!(client.server.client_version(), Some(good.trim_end()));
    }
    let long = format!("SSH-2.0-{}\r\n", "x".repeat(250));
    for bad in [
        "SSH-1.5-x\r\n",
        "GET / HTTP/1.1\r\n",
        "SSH-2.0-a\0b\r\n",
        long.as_str(),
    ] {
        let mut client = Client::new(Config::default());
        assert_eq!(client.server.input(bad.as_bytes()), Err(Error::Version));
    }
    // A line that never ends is not buffered forever.
    let mut client = Client::new(Config::default());
    let endless = format!("SSH-2.0-{}", "x".repeat(300));
    assert_eq!(client.server.input(endless.as_bytes()), Err(Error::Version));
}

#[test]
fn password_login() {
    let mut client = Client::new(Config {
        banner: Some("Authorised use only\n".to_string()),
        ..Config::default()
    });
    client.handshake();
    client.request_userauth();
    let banner = client.expect(msg::USERAUTH_BANNER);
    assert_eq!(
        Reader::new(&banner[1..]).utf8(),
        Ok("Authorised use only\n")
    );
    client.send(&Client::auth_request("ferris", "none"));
    let failure = client.expect(msg::USERAUTH_FAILURE);
    assert_eq!(Reader::new(&failure[1..]).utf8(), Ok("publickey,password"));
    assert!(client.events.is_empty());

    client.send_password("ferris", "wrong");
    match event(&mut client) {
        Event::Auth(request) => {
            assert_eq!(request.user, "ferris");
            let shown = format!("{request:?}");
            assert!(!shown.contains("wrong"), "{shown}");
            match request.method {
                AuthMethod::Password(p) => assert_eq!(p.expose(), b"wrong"),
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
    assert!(!client.server.is_authenticated());
    assert_eq!(client.server.user(), None);
    client.server.reject_auth().unwrap();
    client.collect();
    client.expect(msg::USERAUTH_FAILURE);
    assert_eq!(client.server.accept_auth(), Err(Error::NothingPending));

    client.send_password("ferris", "right");
    client.accept(Restrictions::default());
    assert!(client.server.is_authenticated());
    assert_eq!(client.server.user(), Some("ferris"));
    // Requests after success are ignored.
    client.send_password("root", "x");
    assert!(client.events.is_empty() && client.drain().is_empty());
    assert!(!client.server.is_closed());
}

#[test]
fn input_waits_while_an_answer_is_pending() {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    client.send_password("ferris", "one");
    client.send_password("ferris", "two");
    assert_eq!(client.events.len(), 1);
    assert!(client.drain().is_empty());
    client.events.clear();
    client.server.reject_auth().unwrap();
    client.collect();
    assert_eq!(client.events.len(), 1, "the second attempt is now reported");
    client.expect(msg::USERAUTH_FAILURE);
}

#[test]
fn too_many_failures_close_the_connection() {
    let mut client = Client::new(Config {
        max_auth_tries: 3,
        ..Config::default()
    });
    client.handshake();
    client.request_userauth();
    for attempt in 0..3 {
        client.send_password("ferris", "wrong");
        assert!(matches!(client.events.pop(), Some(Event::Auth(_))));
        client.server.reject_auth().unwrap();
        client.collect();
        client.expect(msg::USERAUTH_FAILURE);
        assert_eq!(client.server.is_closed(), attempt == 2);
    }
    expect_failure(&mut client, Error::AuthLimit);
    assert_eq!(disconnect_reason(&mut client), 2);
}

#[test]
fn refused_methods_also_count() {
    let mut client = Client::new(Config {
        max_auth_tries: 3,
        password_auth: false,
        ..Config::default()
    });
    client.handshake();
    client.request_userauth();
    for _ in 0..3 {
        client.send_password("ferris", "x");
        assert!(client.events.iter().all(|e| !matches!(e, Event::Auth(_))));
    }
    expect_failure(&mut client, Error::AuthLimit);
}

#[test]
fn endless_questions_are_stopped() {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    let blob = user_blob();
    for _ in 0..100 {
        let query = client.publickey_message("ferris", "ssh-ed25519", &blob, None);
        client.send(&query);
        if client.server.is_closed() {
            break;
        }
        client.events.pop();
        client.server.accept_auth().unwrap();
        client.collect();
        client.expect(msg::USERAUTH_PK_OK);
    }
    expect_failure(&mut client, Error::AuthLimit);
}

#[test]
fn changing_the_user_name_is_refused() {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    client.send(&Client::auth_request("alice", "none"));
    client.send(&Client::auth_request("bob", "none"));
    assert_eq!(
        client.server.error(),
        Some(Error::Protocol("user name changed"))
    );
}

#[test]
fn publickey_query_then_signature() {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    let blob = user_blob();

    let query = client.publickey_message("ferris", "ssh-ed25519", &blob, None);
    client.send(&query);
    match event(&mut client) {
        Event::Auth(request) => match request.method {
            AuthMethod::PublicKey { key, signed } => {
                assert_eq!(key.blob(), blob);
                assert!(!signed);
            }
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
    client.server.accept_auth().unwrap();
    client.collect();
    let ok = client.expect(msg::USERAUTH_PK_OK);
    let mut r = Reader::new(&ok[1..]);
    assert_eq!(r.utf8(), Ok("ssh-ed25519"));
    assert_eq!(r.string(), Ok(blob.as_slice()));
    assert!(!client.server.is_authenticated(), "a question is no login");

    let attempt = client.publickey_message("ferris", "ssh-ed25519", &blob, Some(&user_sign));
    client.send(&attempt);
    match client.events.last() {
        Some(Event::Auth(r)) => assert!(matches!(
            r.method,
            AuthMethod::PublicKey { signed: true, .. }
        )),
        other => panic!("{other:?}"),
    }
    client.accept(Restrictions::default());
}

#[test]
fn wrong_signatures_never_reach_the_application() {
    let mut client = Client::new(Config {
        max_auth_tries: 20,
        ..Config::default()
    });
    client.handshake();
    client.request_userauth();
    let blob = user_blob();
    // Signed with the right key over the wrong data.
    let forged = |_: &[u8]| user_sign(b"something else");
    let message = client.publickey_message("ferris", "ssh-ed25519", &blob, Some(&forged));
    client.send(&message);
    client.expect(msg::USERAUTH_FAILURE);
    // A good signature whose algorithm name does not match the request.
    let mut message = client.publickey_message("ferris", "ssh-ed25519", &blob, Some(&user_sign));
    let at = message.len() - 64 - 4 - 11;
    assert_eq!(&message[at..at + 11], b"ssh-ed25519");
    message[at] = b'x';
    client.send(&message);
    client.expect(msg::USERAUTH_FAILURE);
    // Signed for one user name and sent for another of the same length.
    let mut message = client.publickey_message("ferris", "ssh-ed25519", &blob, Some(&user_sign));
    message[5..11].copy_from_slice(b"sirref");
    let mut other = Client::new(Config::default());
    other.handshake();
    other.request_userauth();
    other.session_id = client.session_id;
    other.send(&message);
    other.expect(msg::USERAUTH_FAILURE);
    assert!(other.events.is_empty());
    assert!(client.events.iter().all(|e| !matches!(e, Event::Auth(_))));
}

#[test]
fn ecdsa_login() {
    use p256::ecdsa::signature::Signer;
    let key = p256::ecdsa::SigningKey::from_slice(&[5; 32]).unwrap();
    let point = key.verifying_key().to_sec1_point(false);
    let mut blob = Vec::new();
    blob.put_string("ecdsa-sha2-nistp256");
    blob.put_string("nistp256");
    blob.put_string(point.as_bytes());
    let sign = |data: &[u8]| {
        let signature: p256::ecdsa::Signature = key.sign(data);
        let (r, s) = signature.split_bytes();
        let mut out = Vec::new();
        out.put_mpint(&r);
        out.put_mpint(&s);
        out
    };
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    let message = client.publickey_message("ferris", "ecdsa-sha2-nistp256", &blob, Some(&sign));
    client.send(&message);
    client.accept(Restrictions::default());
}

#[test]
fn none_authentication_only_when_enabled() {
    let mut client = Client::new(Config {
        none_auth: true,
        ..Config::default()
    });
    client.handshake();
    client.request_userauth();
    client.send(&Client::auth_request("console", "none"));
    match client.events.last() {
        Some(Event::Auth(r)) => assert!(matches!(r.method, AuthMethod::None)),
        other => panic!("{other:?}"),
    }
    client.accept(Restrictions::default());
}

#[test]
fn connection_messages_need_a_login() {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.request_userauth();
    client.send(&Client::open_message("session", 0, 1000, 1000));
    assert!(matches!(client.server.error(), Some(Error::Protocol(_))));
}

#[test]
fn terminal_environment_and_window() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1 << 20, 32768);

    let mut pty = Client::request(id, "pty-req", true);
    pty.put_string("xterm-256color");
    for n in [80, 24, 640, 480] {
        pty.put_u32(n);
    }
    pty.put_string([1, 0, 0, 0, 3, 53, 0, 0, 0, 1, 0]);
    client.send(&pty);
    let mut env = Client::request(id, "env", true);
    env.put_string("LANG");
    env.put_string("C.UTF-8");
    client.send(&env);
    client.send(&Client::request(id, "shell", true));

    match event(&mut client) {
        Event::PtyRequest { channel, pty } => {
            assert_eq!(channel, id);
            assert_eq!(
                pty,
                PtyRequest {
                    term: "xterm-256color".into(),
                    size: WindowSize {
                        cols: 80,
                        rows: 24,
                        width_px: 640,
                        height_px: 480
                    },
                    modes: vec![(1, 3), (53, 1)],
                }
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(event(&mut client), Event::Env { name, .. } if name == "LANG"));
    assert!(matches!(
        event(&mut client),
        Event::Start {
            program: Program::Shell,
            original_command: None,
            ..
        }
    ));
    // Replies keep the order of the requests, so nothing may be sent yet.
    assert!(client.drain().is_empty());
    client.server.accept_request(id).unwrap();
    client.collect();
    client.expect(msg::CHANNEL_SUCCESS);
    client.expect(msg::CHANNEL_SUCCESS);
    assert!(client.drain().is_empty());
    client.server.refuse_request(id).unwrap();
    client.collect();
    client.expect(msg::CHANNEL_FAILURE);
    assert_eq!(client.server.accept_request(id), Err(Error::NothingPending));

    // A refused program may be replaced, a running one may not.
    client.send(&Client::exec(id, "true"));
    assert!(matches!(event(&mut client), Event::Start { .. }));
    client.server.accept_request(id).unwrap();
    client.send(&Client::exec(id, "true"));
    client.collect();
    client.expect(msg::CHANNEL_SUCCESS);
    client.expect(msg::CHANNEL_FAILURE);
    assert!(client.events.is_empty());

    let mut change = Client::request(id, "window-change", false);
    for n in [100, 40, 0, 0] {
        change.put_u32(n);
    }
    client.send(&change);
    assert!(matches!(event(&mut client), Event::WindowChange { size, .. } if size.cols == 100));
    let mut signal = Client::request(id, "signal", false);
    signal.put_string("INT");
    client.send(&signal);
    assert!(matches!(event(&mut client), Event::Signal { name, .. } if name == "INT"));
    client.server.exit_signal(id, "KILL", false, "").unwrap();
    client.collect();
    let message = client.expect(msg::CHANNEL_REQUEST);
    assert_eq!(&message[9..20], b"exit-signal");

    client.send(&Client::request(id, "x11-req", true));
    client.expect(msg::CHANNEL_FAILURE);
}

#[test]
fn restrictions_of_the_login_are_enforced() {
    let mut client = Client::new(Config::default());
    client.login_with(Restrictions {
        command: Some("backup".into()),
        no_pty: true,
        no_port_forwarding: true,
    });
    let id = client.open_session(0, 1000, 1000);
    let mut pty = Client::request(id, "pty-req", true);
    pty.put_string("vt100");
    pty.put_bytes(&[0; 16]);
    pty.put_string("");
    client.send(&pty);
    client.expect(msg::CHANNEL_FAILURE);
    assert!(client.events.is_empty());

    let mut subsystem = Client::request(id, "subsystem", true);
    subsystem.put_string("sftp");
    client.send(&subsystem);
    match event(&mut client) {
        Event::Start {
            program,
            original_command,
            ..
        } => {
            assert_eq!(program, Program::Exec(b"backup".to_vec()));
            assert_eq!(original_command, Some(b"sftp".to_vec()));
        }
        other => panic!("{other:?}"),
    }

    let mut open = Client::open_message("direct-tcpip", 1, 1000, 1000);
    open.put_string("localhost");
    open.put_u32(80);
    open.put_string("127.0.0.1");
    open.put_u32(5000);
    client.send(&open);
    let failure = client.expect(msg::CHANNEL_OPEN_FAILURE);
    assert_eq!(failure[5..9], [0, 0, 0, 1]);

    let mut forward = vec![msg::GLOBAL_REQUEST];
    forward.put_string("tcpip-forward");
    forward.put_bool(true);
    forward.put_string("");
    forward.put_u32(8000);
    client.send(&forward);
    client.expect(msg::REQUEST_FAILURE);
    assert!(client.events.is_empty());
}

#[test]
fn receive_window_is_granted_as_data_is_consumed() {
    let window = 64 * 1024;
    let mut client = Client::new(Config {
        window,
        ..Config::default()
    });
    client.login();
    let id = start_exec(&mut client, 0);
    let chunk = vec![1; 32768];
    client.send(&Client::data(id, &chunk));
    client.send(&Client::data(id, &chunk));
    assert_eq!(client.events.len(), 2);
    assert!(client.drain().is_empty(), "nothing consumed yet");
    client.server.consumed(id, 1000).unwrap();
    client.collect();
    assert!(client.drain().is_empty(), "small amounts are collected");
    client.server.consumed(id, 32768).unwrap();
    client.collect();
    let adjust = client.expect(msg::CHANNEL_WINDOW_ADJUST);
    assert_eq!(adjust[5..], 33768u32.to_be_bytes());
    // Consuming more than was received grants nothing extra.
    client.server.consumed(id, usize::MAX).unwrap();
    client.collect();
    let rest = client.drain();
    let granted: u32 = rest
        .iter()
        .map(|m| u32::from_be_bytes(m[5..9].try_into().unwrap()))
        .sum();
    assert!(33768 + granted <= window);

    // Fill exactly what is open and then send one byte too many.
    let open = 33768 + granted as usize;
    client.send(&Client::data(id, &chunk));
    client.send(&Client::data(id, &chunk[..open - chunk.len()]));
    assert!(!client.server.is_closed());
    client.send(&Client::data(id, b"x"));
    assert_eq!(
        client.server.error(),
        Some(Error::Protocol("data beyond the channel window"))
    );
}

#[test]
fn send_window_and_packet_size_of_the_client_are_kept() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 2500, 1000);
    assert_eq!(client.server.send_space(id), 2500);
    assert_eq!(client.server.send_data(id, &[7; 4000]), Ok(2500));
    assert_eq!(client.server.send_data(id, &[7; 4000]), Ok(0));
    client.collect();
    let sizes: Vec<usize> = client.drain().iter().map(|m| m.len() - 9).collect();
    assert_eq!(sizes, [1000, 1000, 500]);

    let mut adjust = Client::simple(msg::CHANNEL_WINDOW_ADJUST, id);
    adjust.put_u32(u32::MAX);
    client.send(&adjust);
    assert!(matches!(event(&mut client), Event::WindowAdjusted { .. }));
    client.send(&adjust);
    assert!(client.server.send_space(id) > 0);
}

#[test]
fn output_is_bounded_while_the_socket_is_slow() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, u32::MAX, 32768);
    let data = vec![0; 3 * 1024 * 1024];
    let sent = client.server.send_data(id, &data).unwrap();
    // The limit of 1 MiB includes the framing.
    assert!((1000 * 1024..=1024 * 1024).contains(&sent), "{sent}");
    assert!(client.server.output().len() < 1100 * 1024);
    assert_eq!(client.server.send_data(id, &data), Ok(0));
    let half = client.server.output().len() / 2;
    client.server.advance_output(half);
    assert!(client.server.send_data(id, &data).unwrap() > 0);
}

#[test]
fn eof_and_close_from_the_client() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = start_exec(&mut client, 4);
    client.send(&Client::simple(msg::CHANNEL_EOF, id));
    assert!(matches!(event(&mut client), Event::Eof { .. }));
    assert_eq!(client.server.send_data(id, b"still"), Ok(5));
    client.send(&Client::simple(msg::CHANNEL_CLOSE, id));
    assert!(matches!(event(&mut client), Event::Closed { .. }));
    let kinds: Vec<u8> = client.drain().iter().map(|m| m[0]).collect();
    assert_eq!(kinds, [msg::CHANNEL_DATA, msg::CHANNEL_CLOSE]);
    client.send(&Client::data(id, b"late"));
    assert_eq!(
        client.server.error(),
        Some(Error::Protocol("message for unknown channel"))
    );
}

#[test]
fn channel_limit_and_unknown_types() {
    let mut client = Client::new(Config {
        max_channels: 2,
        ..Config::default()
    });
    client.login();
    let first = client.open_session(0, 100, 100);
    let second = client.open_session(1, 100, 100);
    assert_ne!(first, second);
    client.send(&Client::open_message("session", 2, 100, 100));
    let failure = client.expect(msg::CHANNEL_OPEN_FAILURE);
    assert_eq!(failure[1..9], [0, 0, 0, 2, 0, 0, 0, 4]);
    client.send(&Client::open_message("x11", 3, 100, 100));
    let failure = client.expect(msg::CHANNEL_OPEN_FAILURE);
    assert_eq!(failure[1..9], [0, 0, 0, 3, 0, 0, 0, 3]);
    assert_eq!(client.server.channel_count(), 2);
}

#[test]
fn local_forwarding() {
    let mut client = Client::new(Config::default());
    client.login();
    let open = |local: u32| {
        let mut out = Client::open_message("direct-tcpip", local, 5000, 1000);
        out.put_string("example.org");
        out.put_u32(443);
        out.put_string("10.0.0.1");
        out.put_u32(51000);
        out
    };
    client.send(&open(1));
    client.send(&open(2));
    let mut ids = Vec::new();
    while let Some(e) = (!client.events.is_empty()).then(|| client.events.remove(0)) {
        match e {
            Event::DirectTcpip {
                channel,
                host,
                port,
                ..
            } => {
                assert_eq!((host.as_str(), port), ("example.org", 443));
                ids.push(channel);
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(client.drain().is_empty());
    assert_eq!(
        client.server.send_data(ids[0], b"early"),
        Err(Error::ChannelState)
    );
    client.server.reject_channel(ids[1]).unwrap();
    client.server.accept_channel(ids[0]).unwrap();
    client.collect();
    let failure = client.expect(msg::CHANNEL_OPEN_FAILURE);
    assert_eq!(failure[1..9], [0, 0, 0, 2, 0, 0, 0, 2]);
    client.expect(msg::CHANNEL_OPEN_CONFIRMATION);
    assert_eq!(client.server.send_data(ids[0], b"reply"), Ok(5));
    assert_eq!(
        client.server.send_stderr(ids[0], b"no"),
        Err(Error::ChannelState)
    );
    assert_eq!(
        client.server.exit_status(ids[0], 0),
        Err(Error::ChannelState)
    );
    client.send(&Client::data(ids[0], b"request"));
    assert!(matches!(event(&mut client), Event::Data { .. }));
}

#[test]
fn remote_forwarding() {
    let mut client = Client::new(Config::default());
    client.login();
    let mut forward = vec![msg::GLOBAL_REQUEST];
    forward.put_string("tcpip-forward");
    forward.put_bool(true);
    forward.put_string("localhost");
    forward.put_u32(0);
    client.send(&forward);
    let mut keepalive = vec![msg::GLOBAL_REQUEST];
    keepalive.put_string("keepalive@openssh.com");
    keepalive.put_bool(true);
    client.send(&keepalive);
    assert!(
        matches!(event(&mut client), Event::ForwardRequest { address, port: 0 } if address == "localhost")
    );
    assert!(client.drain().is_empty(), "replies keep their order");
    assert_eq!(
        client.server.open_forwarded("localhost", 4000, "x", 1),
        Err(Error::Forbidden)
    );
    client.server.accept_forward(4000).unwrap();
    client.collect();
    let success = client.expect(msg::REQUEST_SUCCESS);
    assert_eq!(success[1..], 4000u32.to_be_bytes());
    client.expect(msg::REQUEST_FAILURE);

    let channel = client
        .server
        .open_forwarded("localhost", 4000, "127.0.0.1", 999)
        .unwrap();
    client.collect();
    let open = client.expect(msg::CHANNEL_OPEN);
    let mut r = Reader::new(&open[1..]);
    assert_eq!(r.utf8(), Ok("forwarded-tcpip"));
    assert_eq!(r.u32(), Ok(channel.0));
    r.u32().unwrap();
    r.u32().unwrap();
    assert_eq!(r.utf8(), Ok("localhost"));
    assert_eq!(r.u32(), Ok(4000));
    assert_eq!(r.utf8(), Ok("127.0.0.1"));
    assert_eq!(r.u32(), Ok(999));

    let mut confirm = Client::simple(msg::CHANNEL_OPEN_CONFIRMATION, channel);
    for n in [17, 1000, 500] {
        confirm.put_u32(n);
    }
    client.send(&confirm);
    assert!(matches!(event(&mut client), Event::ChannelOpened { channel: c } if c == channel));
    assert_eq!(client.server.send_data(channel, b"hi"), Ok(2));
    client.collect();
    assert_eq!(client.expect(msg::CHANNEL_DATA)[1..5], [0, 0, 0, 17]);

    // A second one that the client refuses.
    let refused = client
        .server
        .open_forwarded("localhost", 4000, "127.0.0.1", 1000)
        .unwrap();
    client.collect();
    client.expect(msg::CHANNEL_OPEN);
    let mut failure = Client::simple(msg::CHANNEL_OPEN_FAILURE, refused);
    failure.put_u32(2);
    failure.put_string("no");
    failure.put_string("");
    client.send(&failure);
    assert!(matches!(
        event(&mut client),
        Event::ChannelOpenFailed { reason: 2, .. }
    ));

    let cancel = |port: u32| {
        let mut out = vec![msg::GLOBAL_REQUEST];
        out.put_string("cancel-tcpip-forward");
        out.put_bool(true);
        out.put_string("localhost");
        out.put_u32(port);
        out
    };
    client.send(&cancel(4001));
    client.expect(msg::REQUEST_FAILURE);
    client.send(&cancel(4000));
    client.expect(msg::REQUEST_SUCCESS);
    assert!(matches!(
        event(&mut client),
        Event::CancelForward { port: 4000, .. }
    ));
    assert_eq!(
        client.server.open_forwarded("localhost", 4000, "x", 1),
        Err(Error::Forbidden)
    );
}

#[test]
fn keepalives_are_counted() {
    let mut client = Client::new(Config::default());
    client.login();
    client.server.send_keepalive();
    client.server.send_keepalive();
    assert_eq!(client.server.unanswered_keepalives(), 2);
    client.collect();
    client.expect(msg::GLOBAL_REQUEST);
    client.send(&[msg::REQUEST_FAILURE]);
    assert_eq!(client.server.unanswered_keepalives(), 1);
}

#[test]
fn ping_unknown_messages_and_disconnect() {
    let mut client = Client::new(Config::default());
    client.login();
    let mut ping = vec![msg::PING];
    ping.put_string("abc");
    client.send(&ping);
    assert_eq!(
        client.expect(msg::PONG)[1..],
        [0, 0, 0, 3, b'a', b'b', b'c']
    );

    let seq = client.seq_out;
    client.send(&[200, 1, 2, 3]);
    assert_eq!(client.expect(msg::UNIMPLEMENTED)[1..], seq.to_be_bytes());

    let mut bye = vec![msg::DISCONNECT];
    bye.put_u32(11);
    bye.put_string("see you\u{7}");
    bye.put_string("");
    let packet = client.packet(&bye);
    assert_eq!(client.server.input(&packet), Ok(()));
    client.collect();
    assert!(matches!(
        event(&mut client),
        Event::Disconnected { reason: 11, message } if message == "see you"
    ));
    assert!(client.server.is_closed());
    assert_eq!(client.server.input(b"more"), Err(Error::Closed));
    assert!(client.drain().is_empty());
}

#[test]
fn the_application_can_disconnect() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 100, 100);
    client.server.disconnect("Server is shutting down");
    client.collect();
    assert_eq!(disconnect_reason(&mut client), 11);
    assert_eq!(client.server.send_data(id, b"x"), Err(Error::Closed));
    assert_eq!(client.server.send_space(id), 0);
}

#[test]
fn a_bad_tag_ends_the_connection() {
    let mut client = Client::new(Config::default());
    client.login();
    let mut packet = client.packet(&[msg::IGNORE, 0, 0, 0, 0]);
    let last = packet.len() - 1;
    packet[last] ^= 1;
    assert_eq!(client.server.input(&packet), Err(Error::Integrity));
    client.collect();
    assert_eq!(disconnect_reason(&mut client), 5);
}

#[test]
fn rekey_started_by_the_client() {
    for cipher in CipherAlg::ALL {
        for kex in [KexAlg::MlKem768X25519, KexAlg::Curve25519] {
            let offer = Offer {
                kex,
                cipher,
                ..Offer::default()
            };
            let mut client = Client::with_offer(Config::default(), offer);
            client.login();
            let id = start_exec(&mut client, 0);
            for round in 2..4 {
                client.rekey();
                assert_eq!(client.server.key_exchanges(), round);
                client.send(&Client::data(id, b"after"));
                assert!(matches!(event(&mut client), Event::Data { .. }));
                assert_eq!(client.server.send_data(id, b"ok"), Ok(2));
                client.collect();
                client.expect(msg::CHANNEL_DATA);
            }
        }
    }
}

#[test]
fn rekey_started_by_the_server_holds_messages_back() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1 << 20, 32768);
    client.server.start_rekey();
    client.server.start_rekey();
    client.collect();
    let kexinit = client.expect(msg::KEXINIT);
    assert!(client.drain().is_empty(), "only one KEXINIT");

    // The client has not seen it yet and goes on.
    client.send(&Client::exec(id, "ls"));
    assert!(matches!(event(&mut client), Event::Start { .. }));
    client.server.accept_request(id).unwrap();
    assert_eq!(client.server.send_data(id, b"x"), Ok(0));
    assert_eq!(client.server.send_space(id), 0);
    client.server.exit_status(id, 0).unwrap();
    let mut ping = vec![msg::PING];
    ping.put_string("p");
    client.send(&ping);
    assert!(client.drain().is_empty(), "held back");

    client.answer_rekey(kexinit);
    client.expect(msg::CHANNEL_SUCCESS);
    client.expect(msg::CHANNEL_REQUEST);
    client.expect(msg::PONG);
    assert_eq!(client.server.send_data(id, b"x"), Ok(1));
}

#[test]
fn rekey_after_a_number_of_bytes() {
    let mut client = Client::new(Config {
        rekey_bytes: 0,
        ..Config::default()
    });
    client.login();
    let id = client.open_session(0, u32::MAX, 32768);
    // The limit is raised to 64 KiB.
    assert_eq!(client.server.send_data(id, &[0; 32000]), Ok(32000));
    client.collect();
    client.expect(msg::CHANNEL_DATA);
    assert!(client.drain().is_empty());
    client.server.send_data(id, &[0; 40000]).unwrap();
    client.collect();
    client.expect(msg::CHANNEL_DATA);
    client.expect(msg::CHANNEL_DATA);
    let kexinit = client.expect(msg::KEXINIT);
    client.answer_rekey(kexinit);
    assert_eq!(client.server.key_exchanges(), 2);
    assert_eq!(client.server.send_data(id, b"x"), Ok(1));
}

#[test]
fn rekey_after_an_hour() {
    let mut client = Client::new(Config::default());
    client.login();
    client.server.tick(10_000);
    client.server.tick(13_599);
    client.collect();
    assert!(client.drain().is_empty());
    client.server.tick(13_600);
    client.collect();
    let kexinit = client.expect(msg::KEXINIT);
    client.answer_rekey(kexinit);
    client.server.tick(17_199);
    client.collect();
    assert!(client.drain().is_empty());
    client.server.tick(17_200);
    client.collect();
    client.expect(msg::KEXINIT);
}

#[test]
fn a_client_may_not_rekey_forever_before_login() {
    let mut client = Client::new(Config::default());
    client.handshake();
    client.rekey();
    client.rekey();
    client.send_kexinit();
    assert!(matches!(client.server.error(), Some(Error::Protocol(_))));
}

#[test]
fn channel_data_during_the_clients_key_exchange_is_refused() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 100, 100);
    client.send_kexinit();
    client.send(&Client::data(id, b"x"));
    assert!(matches!(client.server.error(), Some(Error::Protocol(_))));
}

/// A terminal request for `channel`.
fn pty_req(channel: ChannelId) -> Vec<u8> {
    let mut pty = Client::request(channel, "pty-req", true);
    pty.put_string("vt100");
    pty.put_bytes(&[0; 16]);
    pty.put_string("");
    pty
}

#[test]
fn requests_that_want_no_reply_do_not_pile_up() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1000, 100);
    client.send(&pty_req(id));
    assert!(matches!(event(&mut client), Event::PtyRequest { .. }));
    // The application takes its time. OpenSSH sends the environment without
    // asking for replies, and a user may resize the window many times.
    for _ in 0..50 {
        let mut env = Client::request(id, "env", false);
        env.put_string("LANG");
        env.put_string("C");
        client.send(&env);
    }
    for _ in 0..500 {
        let mut change = Client::request(id, "window-change", false);
        change.put_bytes(&[0; 16]);
        client.send(&change);
    }
    assert_eq!(client.server.error(), None);
    assert_eq!(client.events.len(), 550);
    client.server.accept_request(id).unwrap();
    client.collect();
    client.expect(msg::CHANNEL_SUCCESS);
    assert!(client.drain().is_empty());
}

#[test]
fn global_requests_that_want_no_reply_do_not_pile_up() {
    let mut client = Client::new(Config::default());
    client.login();
    let mut forward = vec![msg::GLOBAL_REQUEST];
    forward.put_string("tcpip-forward");
    forward.put_bool(true);
    forward.put_string("localhost");
    forward.put_u32(8000);
    client.send(&forward);
    for _ in 0..500 {
        let mut other = vec![msg::GLOBAL_REQUEST];
        other.put_string("keepalive@openssh.com");
        other.put_bool(false);
        client.send(&other);
    }
    assert_eq!(client.server.error(), None);
    client.server.accept_forward(8000).unwrap();
    client.collect();
    client.expect(msg::REQUEST_SUCCESS);
    assert!(client.drain().is_empty());
}

#[test]
fn a_client_packet_size_of_zero_leaves_no_send_space() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1000, 0);
    // An application that sends while there is space must not spin.
    assert_eq!(client.server.send_space(id), 0);
    assert_eq!(client.server.send_data(id, b"x"), Ok(0));
}

#[test]
fn odd_names_do_not_reach_the_application() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = client.open_session(0, 1000, 100);
    let long = "x".repeat(257);
    for name in ["sf\ntp", "", long.as_str()] {
        let mut subsystem = Client::request(id, "subsystem", true);
        subsystem.put_string(name);
        client.send(&subsystem);
        client.expect(msg::CHANNEL_FAILURE);
    }
    let mut env = Client::request(id, "env", true);
    env.put_string("A\nB");
    env.put_string("1");
    client.send(&env);
    client.expect(msg::CHANNEL_FAILURE);
    assert!(client.events.is_empty());

    client.send(&Client::exec(id, "cat"));
    assert!(matches!(event(&mut client), Event::Start { .. }));
    client.server.accept_request(id).unwrap();
    client.collect();
    client.expect(msg::CHANNEL_SUCCESS);
    for name in ["IN\u{1b}T", "", "A B"] {
        let mut signal = Client::request(id, "signal", true);
        signal.put_string(name);
        client.send(&signal);
        client.expect(msg::CHANNEL_FAILURE);
    }
    assert!(client.events.is_empty());
}

#[test]
fn zero_seconds_means_no_renewal_by_time() {
    let mut client = Client::new(Config {
        rekey_seconds: 0,
        ..Config::default()
    });
    client.login();
    client.server.tick(1);
    client.server.tick(1_000_000);
    client.collect();
    assert!(client.drain().is_empty());
}

#[test]
fn held_back_messages_are_never_dropped_in_silence() {
    let mut client = Client::new(Config::default());
    client.login();
    let id = start_exec(&mut client, 0);
    client.send_kexinit();
    client.expect(msg::KEXINIT);
    // More than can be held back, produced by the application between the two
    // messages of the client's key exchange.
    let text = "x".repeat(2 * 1024 * 1024);
    client.server.exit_signal(id, "KILL", false, &text).unwrap();
    let init = client.kex_init_message();
    client.send(&init);
    assert_eq!(client.server.error(), Some(Error::Overflow));
}
