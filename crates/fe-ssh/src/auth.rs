//! User authentication (RFC 4252).

use alloc::string::String;
use alloc::vec::Vec;

use zeroize::Zeroizing;

use crate::Error;
use crate::authorized::Restrictions;
use crate::event::{AuthMethod, AuthRequest, Event, Secret};
use crate::key::{PublicKey, USER_SIGNATURE_ALGORITHMS, key_matches_algorithm};
use crate::msg;
use crate::server::Server;
use crate::wire::{Put, Reader};

const SERVICE: &str = "ssh-connection";
const MAX_USER_NAME: usize = 128;

/// The attempt that the application has not answered yet.
enum Pending {
    /// Method `none`.
    Nothing,
    Password,
    /// A question whether a key would do. Holds what `PK_OK` has to repeat.
    Query {
        algorithm: String,
        blob: Vec<u8>,
    },
    Signed,
}

#[derive(Default)]
pub(crate) struct Auth {
    service: bool,
    user: Option<String>,
    authenticated: bool,
    failures: u32,
    requests: u32,
    pending: Option<Pending>,
    restrictions: Restrictions,
}

impl Auth {
    pub fn authenticated(&self) -> bool {
        self.authenticated
    }

    pub fn user(&self) -> Option<&str> {
        self.user.as_deref().filter(|_| self.authenticated)
    }

    /// Records the service request. True for the first one.
    pub fn start_service(&mut self) -> bool {
        !core::mem::replace(&mut self.service, true)
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    pub fn restrictions(&self) -> &Restrictions {
        &self.restrictions
    }
}

impl Server {
    /// Accepts the pending [`Event::Auth`]. For a signed or password attempt
    /// the client is logged in without restrictions.
    pub fn accept_auth(&mut self) -> Result<(), Error> {
        self.accept_auth_restricted(Restrictions::default())
    }

    /// Accepts the pending attempt and limits what the login may do, as taken
    /// from an [`crate::AuthorizedKey`].
    ///
    /// For an unsigned public key question the restrictions are not stored, pass
    /// them again when the signed attempt arrives.
    pub fn accept_auth_restricted(&mut self, restrictions: Restrictions) -> Result<(), Error> {
        let pending = self.take_pending()?;
        match pending {
            Pending::Query { algorithm, blob } => {
                let mut out = Vec::new();
                out.put_u8(msg::USERAUTH_PK_OK);
                out.put_string(algorithm);
                out.put_string(blob);
                self.send(out);
            }
            Pending::Nothing | Pending::Password | Pending::Signed => {
                self.auth.authenticated = true;
                self.auth.restrictions = restrictions;
                self.send(alloc::vec![msg::USERAUTH_SUCCESS]);
            }
        }
        self.pump();
        Ok(())
    }

    /// Refuses the pending attempt. The connection closes after
    /// [`crate::Config::max_auth_tries`] failures.
    ///
    /// The call may be delayed to slow down password guessing.
    pub fn reject_auth(&mut self) -> Result<(), Error> {
        let pending = self.take_pending()?;
        // Clients start with `none` to learn the methods, that is no failure.
        let counts = !matches!(pending, Pending::Nothing) || self.auth.requests > 1;
        if let Err(error) = self.auth_failure(counts) {
            self.fail(error);
        }
        self.pump();
        Ok(())
    }

    fn take_pending(&mut self) -> Result<Pending, Error> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        self.auth.pending.take().ok_or(Error::NothingPending)
    }

    fn auth_failure(&mut self, counts: bool) -> Result<(), Error> {
        let mut methods = Vec::new();
        if self.config.publickey_auth {
            methods.push("publickey");
        }
        if self.config.password_auth {
            methods.push("password");
        }
        let mut out = Vec::new();
        out.put_u8(msg::USERAUTH_FAILURE);
        out.put_name_list(&methods);
        out.put_bool(false);
        self.send(out);
        if counts {
            self.auth.failures = self.auth.failures.saturating_add(1);
            if self.auth.failures >= self.config.max_auth_tries {
                return Err(Error::AuthLimit);
            }
        }
        Ok(())
    }

    pub(crate) fn on_userauth_request(&mut self, mut r: Reader<'_>) -> Result<(), Error> {
        // RFC 4252 section 5.1: ignore requests after a success.
        if self.auth.authenticated {
            return Ok(());
        }
        if !self.auth.service {
            return Err(Error::Protocol("authentication without service request"));
        }
        let user = r.utf8()?;
        let service = r.utf8()?;
        let method = r.string()?;
        if service != SERVICE {
            return Err(Error::Service);
        }
        // The name ends up in logs and account lookups.
        if user.len() > MAX_USER_NAME || user.chars().any(char::is_control) {
            return Err(Error::Protocol("bad user name"));
        }
        match &self.auth.user {
            Some(first) if first != user => {
                return Err(Error::Protocol("user name changed"));
            }
            Some(_) => {}
            None => self.auth.user = Some(user.into()),
        }
        // Also bounds attempts that are not counted as failures.
        self.auth.requests = self.auth.requests.saturating_add(1);
        if self.auth.requests > self.config.max_auth_tries.saturating_mul(4) {
            return Err(Error::AuthLimit);
        }
        match method {
            b"none" => {
                if !self.config.none_auth {
                    return self.auth_failure(self.auth.requests > 1);
                }
                self.ask(user, AuthMethod::None, Pending::Nothing);
                Ok(())
            }
            b"password" => {
                let change = r.boolean()?;
                let password = r.string()?;
                if change {
                    r.string()?;
                }
                r.end()?;
                if change || !self.config.password_auth {
                    return self.auth_failure(true);
                }
                let secret = Secret(Zeroizing::new(password.to_vec()));
                self.ask(user, AuthMethod::Password(secret), Pending::Password);
                Ok(())
            }
            b"publickey" => self.on_publickey(user, r),
            _ => self.auth_failure(true),
        }
    }

    fn on_publickey(&mut self, user: &str, mut r: Reader<'_>) -> Result<(), Error> {
        let signed = r.boolean()?;
        let algorithm = r.utf8()?;
        let blob = r.string()?;
        let signature = if signed { Some(r.string()?) } else { None };
        r.end()?;

        let known = USER_SIGNATURE_ALGORITHMS.contains(&algorithm);
        let key = PublicKey::from_blob(blob)
            .ok()
            .filter(|key| known && key_matches_algorithm(key, algorithm));
        let Some(key) = key.filter(|_| self.config.publickey_auth) else {
            return self.auth_failure(true);
        };
        let pending = if let Some(signature) = signature {
            // RFC 4252 section 7: what the signature covers.
            let mut data = Vec::new();
            data.put_string(self.session_id.ok_or(Error::KeyExchange)?);
            data.put_u8(msg::USERAUTH_REQUEST);
            data.put_string(user);
            data.put_string(SERVICE);
            data.put_string("publickey");
            data.put_bool(true);
            data.put_string(algorithm);
            data.put_string(blob);
            if !key.verify(algorithm, signature, &data) {
                return self.auth_failure(true);
            }
            Pending::Signed
        } else {
            Pending::Query {
                algorithm: algorithm.into(),
                blob: blob.to_vec(),
            }
        };
        self.ask(user, AuthMethod::PublicKey { key, signed }, pending);
        Ok(())
    }

    fn ask(&mut self, user: &str, method: AuthMethod, pending: Pending) {
        self.auth.pending = Some(pending);
        self.events.push_back(Event::Auth(AuthRequest {
            user: user.into(),
            method,
        }));
    }
}
