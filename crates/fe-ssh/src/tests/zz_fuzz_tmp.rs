use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::client::*;
use crate::msg;
use crate::wire::{Put, Reader};
use crate::*;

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

fn message(d: &mut Dice, ids: &[u32]) -> Vec<u8> {
    let id = if ids.is_empty() || d.below(20) == 0 { d.below(6) as u32 } else { ids[d.below(ids.len())] };
    let ch = ChannelId(id);
    let want = d.below(2) == 0;
    match d.below(22) {
        0 => Client::open_message("session", d.below(9) as u32, d.below(3000) as u32, d.below(3) as u32 * 500),
        1 => {
            let mut m = Client::open_message("direct-tcpip", 2, 1000, 100);
            m.put_string("host");
            m.put_u32(d.below(70000) as u32);
            m.put_string("o");
            m.put_u32(1);
            m
        }
        2 => {
            let mut m = Client::request(ch, "pty-req", want);
            m.put_string("xterm");
            m.put_bytes(&[0; 16]);
            m.put_string("");
            m
        }
        3 => {
            let mut m = Client::request(ch, "env", want);
            m.put_string("A");
            m.put_string("B");
            m
        }
        4 => {
            let mut m = Client::request(ch, "exec", want);
            m.put_string("x");
            m
        }
        5 => {
            let mut m = Client::request(ch, "window-change", want);
            m.put_bytes(&[0; 16]);
            m
        }
        6 => Client::data(ch, &alloc::vec![1; d.below(2000)]),
        7 => {
            let mut m = Client::simple(msg::CHANNEL_WINDOW_ADJUST, ch);
            m.put_u32(d.next() as u32);
            m
        }
        8 => Client::simple(msg::CHANNEL_EOF, ch),
        9 => Client::simple(msg::CHANNEL_CLOSE, ch),
        10 => {
            let mut m = Client::simple(msg::CHANNEL_OPEN_CONFIRMATION, ch);
            for n in [1u32, 1000, 100] {
                m.put_u32(n);
            }
            m
        }
        11 => {
            let mut m = Client::simple(msg::CHANNEL_OPEN_FAILURE, ch);
            m.put_u32(1);
            m.put_string("");
            m.put_string("");
            m
        }
        12 | 13 => {
            let mut m = alloc::vec![msg::GLOBAL_REQUEST];
            m.put_string(if d.below(3) == 0 { "cancel-tcpip-forward" } else { "tcpip-forward" });
            m.put_bool(want);
            m.put_string("localhost");
            m.put_u32(d.below(3) as u32 * 1000);
            m
        }
        14 => alloc::vec![msg::REQUEST_SUCCESS],
        15 => {
            let mut m = alloc::vec![msg::PING];
            m.put_string(alloc::vec![0; d.below(100)]);
            m
        }
        16 => alloc::vec![msg::IGNORE, 0, 0, 0, 0],
        17 => (0..1 + d.below(40)).map(|_| d.next() as u8).collect(),
        18 => {
            let mut m = Client::request(ch, "signal", want);
            m.put_string("INT");
            m
        }
        19 => {
            let mut m = Client::request(ch, "shell", want);
            if d.below(2) == 0 { m.pop(); }
            m
        }
        _ => Client::data(ch, b"z"),
    }
}

fn api(s: &mut Server, d: &mut Dice, ids: &mut Vec<u32>) {
    let id = if ids.is_empty() || d.below(10) == 0 { d.below(8) as u32 } else { ids[d.below(ids.len())] };
    let c = ChannelId(id);
    match d.below(20) {
        0 => { let _ = s.accept_request(c); }
        1 => { let _ = s.refuse_request(c); }
        2 => { let _ = s.accept_channel(c); }
        3 => { let _ = s.reject_channel(c); }
        4 => { let _ = s.send_data(c, &alloc::vec![0; d.below(5000)]); }
        5 => { let _ = s.send_stderr(c, b"e"); }
        6 => { let _ = s.consumed(c, if d.below(2) == 0 { usize::MAX } else { d.below(3000) }); }
        7 => { let _ = s.send_eof(c); }
        8 => { let _ = s.close_channel(c); }
        9 => { let _ = s.exit_status(c, 1); }
        10 => { let _ = s.exit_signal(c, "INT", false, ""); }
        11 => { let _ = s.accept_forward(1000 * d.below(3) as u16); }
        12 => { let _ = s.refuse_forward(); }
        13 => { if let Ok(n) = s.open_forwarded("localhost", 1000 * d.below(3) as u16, "a", 1) { ids.push(n.0); } }
        14 => s.send_keepalive(),
        15 => { if d.below(3) == 0 { s.start_rekey() } }
        16 => s.tick(d.below(100_000) as u64),
        17 => { let _ = s.accept_auth(); let _ = s.reject_auth(); }
        18 => { s.advance_output(d.below(100)); let _ = s.send_space(c); }
        _ => { let _ = s.channel_count(); if d.below(400) == 0 { s.disconnect("x") } }
    }
}

#[test]
fn calls_in_any_order() {
    let mut dice = Dice(0xabcdef0123456789);
    let (mut rekeys, mut total) = (0u32, 0u64);
    for round in 0..2500 {
        let mut client = Client::new(Config { max_channels: 1 + dice.below(6), ..Config::default() });
        client.login();
        let mut ids: Vec<u32> = Vec::new();
        for _ in 0..400 {
            if client.server.is_closed() {
                break;
            }
            total += 1;
            match dice.below(10) {
                0..=3 => {
                    let m = message(&mut dice, &ids);
                    if m[0] == msg::KEXINIT || m[0] == msg::NEWKEYS || m[0] == msg::DISCONNECT {
                        continue;
                    }
                    let p = client.packet(&m);
                    let _ = client.server.input(&p);
                }
                4..=8 => api(&mut client.server, &mut dice, &mut ids),
                _ => {
                    if dice.below(8) == 0 {
                        client.collect();
                        client.drain();
                        if !client.server.is_closed() {
                            client.rekey();
                            rekeys += 1;
                        }
                    }
                }
            }
            while let Some(e) = client.server.poll_event() {
                match e {
                    Event::SessionOpened { channel } | Event::DirectTcpip { channel, .. } => ids.push(channel.0),
                    Event::Closed { channel } => ids.retain(|&i| i != channel.0),
                    _ => {}
                }
            }
            // A server rekey has to be answered, or nothing more is sent.
            client.collect();
            let waiting = client.drain();
            if let Some(k) = waiting.iter().find(|m| m[0] == msg::KEXINIT) {
                if !client.server.is_closed() && dice.below(3) != 0 {
                    client.answer_rekey(k.clone());
                    rekeys += 1;
                } else {
                    break;
                }
            }
        }
        let _ = round;
    }
    extern crate std;
    std::println!("steps {total} rekeys {rekeys}");
}

fn damage(data: &mut Vec<u8>, d: &mut Dice) {
    for _ in 0..1 + d.below(4) {
        if data.is_empty() {
            return;
        }
        let at = d.below(data.len());
        match d.below(5) {
            0 => data[at] ^= 1 << d.below(8),
            1 => data[at] = d.next() as u8,
            2 => { data.remove(at); }
            3 => data.insert(at, b" \t\"=,!/*?:.0123456789\\\n\xff"[d.below(23)]),
            _ => data.truncate(at),
        }
    }
}

#[test]
fn damaged_key_texts() {
    let mut d = Dice(777);
    let key = HostKey::from_seed(&[1; 32]);
    let public = key.public().to_line("c");
    let lines = [
        format!("from=\"10.0.0.0/8,!10.0.0.1,fe80::/10,*.x\",command=\"a \\\"b\\\"\",restrict {public}"),
        public.clone(),
    ];
    let pem = key.to_openssh("comment", &mut rng(2));
    let body: String = pem.lines().filter(|l| !l.starts_with('-')).collect();
    let binary = crate::base64::decode(body.as_bytes()).unwrap();
    for _ in 0..300_000 {
        let mut line = lines[d.below(2)].clone().into_bytes();
        damage(&mut line, &mut d);
        if let Ok(text) = core::str::from_utf8(&line) {
            let keys = AuthorizedKeys::parse(text);
            let _ = keys.find(&key.public(), Some("10.0.0.2".parse().unwrap()));
            let _ = keys.find(&key.public(), Some("fe80::1".parse().unwrap()));
        }
    }
    for _ in 0..100_000 {
        let mut b = binary.clone();
        damage(&mut b, &mut d);
        let text = format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
            crate::base64::encode(&b, true)
        );
        let _ = HostKey::from_openssh(&text);
        let mut t = pem.as_bytes().to_vec();
        damage(&mut t, &mut d);
        if let Ok(t) = core::str::from_utf8(&t) {
            let _ = HostKey::from_openssh(t);
        }
    }
    let _ = Reader::new(&[]).u8();
}
