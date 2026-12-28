//! A small SSH client, just enough to drive the server.
//!
//! The key exchange and key derivation are written again here instead of using
//! the server's functions. The packet ciphers are shared, they have their own
//! known answer tests.

use alloc::string::String;
use alloc::vec::Vec;

use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use ml_kem::{DecapsulationKey, MlKem768, Seed};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};

use crate::cipher::{Cipher, CipherAlg, MAC_NAME};
use crate::kex::KexAlg;
use crate::msg;
use crate::wire::{Put, Reader};
use crate::{ChannelId, Config, Event, HostKey, Random, Restrictions, Server};

pub const VERSION: &str = "SSH-2.0-TestClient_1.0";

/// Makes the signature bytes for the given data.
type Sign<'a> = dyn Fn(&[u8]) -> Vec<u8> + 'a;

/// Repeatable randomness.
pub fn rng(seed: u8) -> impl Random + 'static {
    let mut counter = 0u64;
    move |out: &mut [u8]| {
        for chunk in out.chunks_mut(32) {
            counter += 1;
            let mut hash = Sha256::new();
            hash.update([seed]);
            hash.update(counter.to_be_bytes());
            chunk.copy_from_slice(&hash.finalize()[..chunk.len()]);
        }
    }
}

pub fn host_key() -> HostKey {
    HostKey::from_seed(&[42; 32])
}

/// What a client puts into its `KEXINIT`.
#[derive(Clone, Copy)]
pub struct Offer {
    pub kex: KexAlg,
    pub cipher: CipherAlg,
    pub strict: bool,
    pub ext_info: bool,
}

impl Default for Offer {
    fn default() -> Self {
        Offer {
            kex: KexAlg::Curve25519,
            cipher: CipherAlg::ChaCha20Poly1305,
            strict: true,
            ext_info: true,
        }
    }
}

enum Secrets {
    Curve {
        x: StaticSecret,
        public: Vec<u8>,
    },
    Hybrid {
        x: StaticSecret,
        pq: alloc::boxed::Box<DecapsulationKey<MlKem768>>,
        public: Vec<u8>,
    },
}

pub struct Client {
    pub server: Server,
    pub offer: Offer,
    cipher_out: Cipher,
    cipher_in: Cipher,
    pub seq_out: u32,
    seq_in: u32,
    /// Bytes from the server that have not been parsed.
    received: Vec<u8>,
    /// Everything that was fed to the server.
    pub sent: Vec<u8>,
    /// Events that no test has looked at.
    pub events: Vec<Event>,
    pub session_id: Option<[u8; 32]>,
    pub server_version: String,
    server_kexinit: Vec<u8>,
    my_kexinit: Vec<u8>,
    secrets: Option<Secrets>,
    next_keys: Option<(Cipher, Cipher)>,
}

impl Client {
    pub fn new(config: Config) -> Client {
        Client::with_offer(config, Offer::default())
    }

    pub fn with_offer(config: Config, offer: Offer) -> Client {
        Client {
            server: Server::new(config, rng(1), host_key()),
            offer,
            cipher_out: Cipher::None,
            cipher_in: Cipher::None,
            seq_out: 0,
            seq_in: 0,
            received: Vec::new(),
            sent: Vec::new(),
            events: Vec::new(),
            session_id: None,
            server_version: String::new(),
            server_kexinit: Vec::new(),
            my_kexinit: Vec::new(),
            secrets: None,
            next_keys: None,
        }
    }

    /// Feeds raw bytes to the server and collects its events and output.
    pub fn raw(&mut self, data: &[u8]) {
        self.sent.extend_from_slice(data);
        let _ = self.server.input(data);
        self.collect();
    }

    /// Takes events and output that a server call produced.
    pub fn collect(&mut self) {
        while let Some(event) = self.server.poll_event() {
            self.events.push(event);
        }
        self.received.extend(self.server.take_output());
    }

    pub fn packet(&mut self, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        self.cipher_out
            .seal(self.seq_out, payload, &mut |pad| pad.fill(0), &mut out);
        self.seq_out = self.seq_out.wrapping_add(1);
        out
    }

    pub fn send(&mut self, payload: &[u8]) {
        let packet = self.packet(payload);
        self.raw(&packet);
    }

    /// The next message from the server, if any.
    pub fn recv(&mut self) -> Option<Vec<u8>> {
        let head = *self.received.first_chunk::<4>()?;
        let size = self.cipher_in.packet_size(self.seq_in, head).unwrap();
        if self.received.len() < size {
            return None;
        }
        let payload = self
            .cipher_in
            .open(self.seq_in, &self.received[..size])
            .unwrap()
            .to_vec();
        self.received.drain(..size);
        self.seq_in = self.seq_in.wrapping_add(1);
        // Keys change right after NEWKEYS, whenever the message is read.
        if payload[0] == msg::NEWKEYS {
            let (cipher_in, _) = self.next_keys.as_mut().unwrap();
            self.cipher_in = core::mem::replace(cipher_in, Cipher::None);
            if self.offer.strict {
                self.seq_in = 0;
            }
        }
        Some(payload)
    }

    pub fn expect(&mut self, kind: u8) -> Vec<u8> {
        let payload = self.recv().unwrap_or_else(|| {
            panic!(
                "expected message {kind}, got nothing, server error {:?}",
                self.server.error()
            )
        });
        assert_eq!(
            payload[0],
            kind,
            "unexpected message, server error {:?}",
            self.server.error()
        );
        payload
    }

    /// Every message that is waiting.
    pub fn drain(&mut self) -> Vec<Vec<u8>> {
        core::iter::from_fn(|| self.recv()).collect()
    }

    pub fn start(&mut self) {
        self.raw(alloc::format!("{VERSION}\r\n").as_bytes());
        let end = self.received.iter().position(|&b| b == b'\n').unwrap();
        self.server_version = String::from_utf8(self.received[..end - 1].to_vec()).unwrap();
        self.received.drain(..=end);
        self.server_kexinit = self.expect(msg::KEXINIT);
    }

    pub fn kexinit(&self) -> Vec<u8> {
        let mut kex = self.offer.kex.name().into();
        if self.offer.ext_info {
            kex = alloc::format!("{kex},ext-info-c");
        }
        if self.offer.strict {
            kex = alloc::format!("{kex},kex-strict-c-v00@openssh.com");
        }
        let cipher = self.offer.cipher.name();
        let mut out = alloc::vec![msg::KEXINIT];
        out.put_bytes(&[5; 16]);
        for list in [
            kex.as_str(),
            "ssh-ed25519",
            cipher,
            cipher,
            MAC_NAME,
            MAC_NAME,
            "none",
            "none",
            "",
            "",
        ] {
            out.put_string(list);
        }
        out.put_bool(false);
        out.put_u32(0);
        out
    }

    /// Records a `KEXINIT` that a test sends itself.
    pub fn set_kexinit(&mut self, payload: Vec<u8>) {
        self.my_kexinit = payload;
    }

    pub fn send_kexinit(&mut self) {
        self.my_kexinit = self.kexinit();
        let payload = self.my_kexinit.clone();
        self.send(&payload);
    }

    pub fn kex_init_message(&mut self) -> Vec<u8> {
        let x = StaticSecret::from([9; 32]);
        let x_public = X25519Public::from(&x);
        let (secrets, value) = match self.offer.kex {
            KexAlg::MlKem768X25519 => {
                let pq = alloc::boxed::Box::new(DecapsulationKey::<MlKem768>::from_seed(
                    Seed::from([7; 64]),
                ));
                let mut public = {
                    use ml_kem::kem::KeyExport;
                    pq.encapsulation_key().to_bytes().to_vec()
                };
                public.extend_from_slice(x_public.as_bytes());
                (
                    Secrets::Hybrid {
                        x,
                        pq,
                        public: public.clone(),
                    },
                    public,
                )
            }
            _ => {
                let public = x_public.as_bytes().to_vec();
                (
                    Secrets::Curve {
                        x,
                        public: public.clone(),
                    },
                    public,
                )
            }
        };
        self.secrets = Some(secrets);
        let mut out = alloc::vec![msg::KEX_INIT];
        out.put_string(value);
        out
    }

    /// Handles the reply and `NEWKEYS` of the server and sends ours.
    pub fn finish_kex(&mut self) {
        let reply = self.expect(msg::KEX_REPLY);
        let mut r = Reader::new(&reply[1..]);
        let host_blob = r.string().unwrap();
        let server_value = r.string().unwrap();
        let signature = r.string().unwrap();
        assert!(r.rest().is_empty());
        assert_eq!(host_blob, host_key().public().blob());

        let mut secret = Vec::new();
        let client_value = match self.secrets.take().unwrap() {
            Secrets::Curve { x, public } => {
                let peer: [u8; 32] = server_value.try_into().unwrap();
                let shared = x.diffie_hellman(&X25519Public::from(peer));
                secret.put_mpint(shared.as_bytes());
                public
            }
            Secrets::Hybrid { x, pq, public } => {
                use ml_kem::kem::Decapsulate;
                let (ciphertext, peer) = server_value.split_at(1088);
                let pq_shared = pq.decapsulate(ciphertext.try_into().unwrap());
                let peer: [u8; 32] = peer.try_into().unwrap();
                let shared = x.diffie_hellman(&X25519Public::from(peer));
                let mut hash = Sha256::new();
                hash.update(pq_shared);
                hash.update(shared.as_bytes());
                secret.put_string(hash.finalize());
                public
            }
        };

        let mut data = Vec::new();
        for part in [
            VERSION.as_bytes(),
            self.server_version.as_bytes(),
            &self.my_kexinit,
            &self.server_kexinit,
            host_blob,
            &client_value,
            server_value,
        ] {
            data.put_string(part);
        }
        data.put_bytes(&secret);
        let hash: [u8; 32] = Sha256::digest(&data).into();

        let mut blob = Reader::new(host_blob);
        blob.string().unwrap();
        let key = VerifyingKey::from_bytes(blob.string().unwrap().try_into().unwrap()).unwrap();
        let mut sig = Reader::new(signature);
        assert_eq!(sig.string().unwrap(), b"ssh-ed25519");
        let sig = ed25519_dalek::Signature::from_slice(sig.string().unwrap()).unwrap();
        key.verify(&hash, &sig).expect("host signature");

        let session = *self.session_id.get_or_insert(hash);
        let derive = |letter: u8, len: usize| {
            let mut out = Vec::new();
            while out.len() < len {
                let mut h = Sha256::new();
                h.update(&secret);
                h.update(hash);
                if out.is_empty() {
                    h.update([letter]);
                    h.update(session);
                } else {
                    h.update(&out);
                }
                out.extend_from_slice(&h.finalize());
            }
            out.truncate(len);
            out
        };
        let alg = self.offer.cipher;
        let make = |iv, key, mac| {
            Cipher::new(
                alg,
                &derive(key, alg.key_len()),
                &derive(iv, alg.iv_len()),
                &derive(mac, alg.mac_key_len()),
            )
            .unwrap()
        };
        self.next_keys = Some((make(b'B', b'D', b'F'), make(b'A', b'C', b'E')));
        self.expect(msg::NEWKEYS);
        self.send(&[msg::NEWKEYS]);
        let (_, cipher_out) = self.next_keys.take().unwrap();
        self.cipher_out = cipher_out;
        if self.offer.strict {
            self.seq_out = 0;
        }
    }

    /// Version exchange and first key exchange.
    pub fn handshake(&mut self) {
        self.start();
        self.send_kexinit();
        let init = self.kex_init_message();
        self.send(&init);
        self.finish_kex();
        if self.offer.ext_info {
            self.expect(msg::EXT_INFO);
        }
    }

    /// A complete key exchange that the client starts.
    pub fn rekey(&mut self) {
        self.send_kexinit();
        self.server_kexinit = self.expect(msg::KEXINIT);
        let init = self.kex_init_message();
        self.send(&init);
        self.finish_kex();
    }

    /// Completes an exchange that the server started with `kexinit`.
    pub fn answer_rekey(&mut self, kexinit: Vec<u8>) {
        assert_eq!(kexinit[0], msg::KEXINIT);
        self.server_kexinit = kexinit;
        self.send_kexinit();
        let init = self.kex_init_message();
        self.send(&init);
        self.finish_kex();
    }

    pub fn request_userauth(&mut self) {
        let mut out = alloc::vec![msg::SERVICE_REQUEST];
        out.put_string("ssh-userauth");
        self.send(&out);
        self.expect(msg::SERVICE_ACCEPT);
    }

    pub fn auth_request(user: &str, method: &str) -> Vec<u8> {
        let mut out = alloc::vec![msg::USERAUTH_REQUEST];
        out.put_string(user);
        out.put_string("ssh-connection");
        out.put_string(method);
        out
    }

    pub fn send_password(&mut self, user: &str, password: &str) {
        let mut out = Client::auth_request(user, "password");
        out.put_bool(false);
        out.put_string(password);
        self.send(&out);
    }

    /// A public key attempt, signed with `key` when given.
    pub fn publickey_message(
        &self,
        user: &str,
        algorithm: &str,
        blob: &[u8],
        sign: Option<&Sign>,
    ) -> Vec<u8> {
        let mut out = Client::auth_request(user, "publickey");
        out.put_bool(sign.is_some());
        out.put_string(algorithm);
        out.put_string(blob);
        if let Some(sign) = sign {
            let mut data = Vec::new();
            data.put_string(self.session_id.unwrap());
            data.put_bytes(&out);
            let mut signature = Vec::new();
            signature.put_string(algorithm);
            signature.put_string(sign(&data));
            out.put_string(signature);
        }
        out
    }

    /// Accepts the pending attempt and checks that the client is told.
    pub fn accept(&mut self, restrictions: Restrictions) {
        assert!(matches!(self.events.pop(), Some(Event::Auth(_))));
        self.server.accept_auth_restricted(restrictions).unwrap();
        self.collect();
        self.expect(msg::USERAUTH_SUCCESS);
    }

    pub fn login_with(&mut self, restrictions: Restrictions) {
        self.handshake();
        self.request_userauth();
        self.send_password("ferris", "secret");
        self.accept(restrictions);
    }

    pub fn login(&mut self) {
        self.login_with(Restrictions::default());
    }

    pub fn open_message(kind: &str, local: u32, window: u32, max_packet: u32) -> Vec<u8> {
        let mut out = alloc::vec![msg::CHANNEL_OPEN];
        out.put_string(kind);
        out.put_u32(local);
        out.put_u32(window);
        out.put_u32(max_packet);
        out
    }

    /// Opens a session and returns the server's id for it.
    pub fn open_session(&mut self, local: u32, window: u32, max_packet: u32) -> ChannelId {
        let out = Client::open_message("session", local, window, max_packet);
        self.send(&out);
        let reply = self.expect(msg::CHANNEL_OPEN_CONFIRMATION);
        let mut r = Reader::new(&reply[1..]);
        assert_eq!(r.u32().unwrap(), local);
        let id = ChannelId(r.u32().unwrap());
        match self.events.pop() {
            Some(Event::SessionOpened { channel }) => assert_eq!(channel, id),
            other => panic!("{other:?}"),
        }
        id
    }

    pub fn request(channel: ChannelId, name: &str, want_reply: bool) -> Vec<u8> {
        let mut out = alloc::vec![msg::CHANNEL_REQUEST];
        out.put_u32(channel.0);
        out.put_string(name);
        out.put_bool(want_reply);
        out
    }

    pub fn exec(channel: ChannelId, command: &str) -> Vec<u8> {
        let mut out = Client::request(channel, "exec", true);
        out.put_string(command);
        out
    }

    pub fn data(channel: ChannelId, data: &[u8]) -> Vec<u8> {
        let mut out = alloc::vec![msg::CHANNEL_DATA];
        out.put_u32(channel.0);
        out.put_string(data);
        out
    }

    /// A message with only the channel number.
    pub fn simple(kind: u8, channel: ChannelId) -> Vec<u8> {
        let mut out = alloc::vec![kind];
        out.put_u32(channel.0);
        out
    }
}

/// A user key for public key tests.
pub fn user_key() -> SigningKey {
    SigningKey::from_bytes(&[3; 32])
}

pub fn user_blob() -> Vec<u8> {
    HostKey::from_seed(&[3; 32]).public().blob().to_vec()
}

pub fn user_sign(data: &[u8]) -> Vec<u8> {
    user_key().sign(data).to_bytes().to_vec()
}
