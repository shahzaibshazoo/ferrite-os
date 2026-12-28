//! `authorized_keys` files.

use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::IpAddr;

use crate::key::PublicKey;

/// What a login may not do. The default allows everything.
///
/// Pass it to [`crate::Server::accept_auth_restricted`] and the library
/// enforces it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restrictions {
    /// Run this instead of whatever shell, command or subsystem is asked for.
    pub command: Option<String>,
    /// Refuse terminal requests.
    pub no_pty: bool,
    /// Refuse forwarding in both directions.
    pub no_port_forwarding: bool,
}

/// One usable line of an `authorized_keys` file.
#[derive(Clone, Debug)]
pub struct AuthorizedKey {
    /// The key that may log in.
    pub key: PublicKey,
    /// Limits for logins with this key.
    pub restrictions: Restrictions,
    /// Pattern list of addresses the login may come from.
    pub from: Option<String>,
    /// Free text after the key.
    pub comment: String,
}

impl AuthorizedKey {
    /// True when the line allows a login from `peer`. A line with `from=` never
    /// matches when the address is not known.
    pub fn allows_address(&self, peer: Option<IpAddr>) -> bool {
        match &self.from {
            None => true,
            Some(list) => peer.is_some_and(|peer| address_matches(list, peer)),
        }
    }
}

/// The parsed contents of an `authorized_keys` file.
///
/// Understood options are `from=`, `command=`, `restrict`, `no-pty`, `pty`,
/// `no-port-forwarding`, `port-forwarding` and the switches for agent, X11 and
/// user rc, which have no effect because those features do not exist here. A line
/// with any other option is ignored as a whole, so that a limit this library
/// cannot enforce never turns into an unlimited login.
///
/// Host names in `from=` patterns cannot match because no names are looked up.
/// A list that forbids a host name (`!name`) therefore allows nobody, since there
/// is no telling whether the peer is that host.
#[derive(Clone, Debug, Default)]
pub struct AuthorizedKeys {
    entries: Vec<AuthorizedKey>,
    ignored: Vec<usize>,
}

impl AuthorizedKeys {
    /// Parses a whole file. Broken lines never make the call fail.
    pub fn parse(text: &str) -> AuthorizedKeys {
        let mut keys = AuthorizedKeys::default();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match parse_line(line) {
                Some(entry) => keys.entries.push(entry),
                None => keys.ignored.push(number + 1),
            }
        }
        keys
    }

    /// The usable lines in file order.
    pub fn entries(&self) -> &[AuthorizedKey] {
        &self.entries
    }

    /// Numbers of the lines that were ignored, counted from 1, for the log.
    pub fn ignored_lines(&self) -> &[usize] {
        &self.ignored
    }

    /// The first line that holds `key` and allows a login from `peer`.
    pub fn find(&self, key: &PublicKey, peer: Option<IpAddr>) -> Option<&AuthorizedKey> {
        self.entries
            .iter()
            .find(|entry| entry.key == *key && entry.allows_address(peer))
    }
}

fn is_key_type(word: &str) -> bool {
    word.starts_with("ssh-") || word.starts_with("ecdsa-") || word.starts_with("sk-")
}

fn parse_line(line: &str) -> Option<AuthorizedKey> {
    let mut entry_restrictions = Restrictions::default();
    let mut from = None;
    let first = line.split([' ', '\t']).next()?;
    let key_part = if is_key_type(first) {
        line
    } else {
        parse_options(line, &mut entry_restrictions, &mut from)?.trim_start()
    };
    let (key, comment) = PublicKey::from_line(key_part).ok()?;
    Some(AuthorizedKey {
        key,
        restrictions: entry_restrictions,
        from,
        comment: comment.to_owned(),
    })
}

/// Parses the option list at the start of `line` and returns what follows it.
fn parse_options<'a>(
    mut line: &'a str,
    restrictions: &mut Restrictions,
    from: &mut Option<String>,
) -> Option<&'a str> {
    loop {
        let end = line.find(['=', ',', ' ', '\t'])?;
        let name = line[..end].to_ascii_lowercase();
        line = &line[end..];
        if let Some(rest) = line.strip_prefix('=') {
            let (value, rest) = quoted(rest)?;
            line = rest;
            let slot = match name.as_str() {
                "command" => &mut restrictions.command,
                "from" => &mut *from,
                _ => return None,
            };
            // Which of two values counts is not obvious, so neither does.
            if slot.replace(value).is_some() {
                return None;
            }
        } else {
            match name.as_str() {
                "restrict" => {
                    restrictions.no_pty = true;
                    restrictions.no_port_forwarding = true;
                }
                "no-pty" => restrictions.no_pty = true,
                "pty" => restrictions.no_pty = false,
                "no-port-forwarding" => restrictions.no_port_forwarding = true,
                "port-forwarding" => restrictions.no_port_forwarding = false,
                "no-agent-forwarding"
                | "agent-forwarding"
                | "no-x11-forwarding"
                | "x11-forwarding"
                | "no-user-rc"
                | "user-rc" => {}
                _ => return None,
            }
        }
        match line.strip_prefix(',') {
            Some(rest) => line = rest,
            None if line.starts_with([' ', '\t']) => return Some(line),
            None => return None,
        }
    }
}

/// Reads `"value"` where `\"` stands for a quote.
fn quoted(text: &str) -> Option<(String, &str)> {
    let mut chars = text.strip_prefix('"')?.char_indices().peekable();
    let mut value = String::new();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((value.to_string(), &text[at + 2..])),
            '\\' if chars.peek().is_some_and(|&(_, next)| next == '"') => {
                value.push('"');
                chars.next();
            }
            _ => value.push(c),
        }
    }
    None
}

/// The pattern list rules of `ssh_config(5)`: a matching negated pattern
/// forbids, otherwise one positive match is needed.
fn address_matches(list: &str, peer: IpAddr) -> bool {
    let peer = peer.to_canonical();
    let text = peer.to_string();
    let mut allowed = false;
    for item in list.split(',') {
        let item = item.trim();
        let (negated, pattern) = match item.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, item),
        };
        let hit = if pattern.contains('/') {
            match cidr_contains(pattern, peer) {
                Some(hit) => hit,
                // A network that cannot be read must not be skipped, it may
                // have been meant to forbid something.
                None => return false,
            }
        } else if let Ok(address) = pattern.parse::<IpAddr>() {
            // The same address can be written in many ways.
            address.to_canonical() == peer
        } else {
            wildcard(
                pattern.to_ascii_lowercase().as_bytes(),
                text.to_ascii_lowercase().as_bytes(),
            )
        };
        if negated && !hit && !is_address_pattern(pattern) {
            // A forbidden name cannot be checked, so it may be this peer.
            return false;
        }
        if hit {
            if negated {
                return false;
            }
            allowed = true;
        }
    }
    allowed
}

/// True when `pattern` is made to be compared with an address and not with a
/// host name.
fn is_address_pattern(pattern: &str) -> bool {
    let v6 = pattern.contains(':');
    pattern.bytes().all(|b| {
        matches!(b, b'0'..=b'9' | b'.' | b'*' | b'?')
            || (v6 && (b == b':' || b.is_ascii_hexdigit()))
    })
}

/// `None` when the pattern is not a correct network, for example when bits are
/// set outside the mask.
fn cidr_contains(pattern: &str, peer: IpAddr) -> Option<bool> {
    let (address, bits) = pattern.split_once('/')?;
    let address: IpAddr = address.parse().ok()?;
    let bits: u32 = bits.parse().ok()?;
    let (network, width, host) = match (address, peer) {
        (IpAddr::V4(a), IpAddr::V4(p)) => (u128::from(a.to_bits()), 32, Some(p.to_bits().into())),
        (IpAddr::V4(a), _) => (u128::from(a.to_bits()), 32, None),
        (IpAddr::V6(a), IpAddr::V6(p)) => (a.to_bits(), 128, Some(p.to_bits())),
        (IpAddr::V6(a), _) => (a.to_bits(), 128, None),
    };
    if bits > width {
        return None;
    }
    let host_bits = width - bits;
    let low = 1u128
        .checked_shl(host_bits)
        .map_or(u128::MAX, |bit| bit - 1);
    if network & low != 0 {
        return None;
    }
    Some(host.is_some_and(|host: u128| host & !low == network))
}

/// `*` matches any run of characters and `?` exactly one.
fn wildcard(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HostKey;
    use alloc::format;

    fn line(seed: u8) -> String {
        HostKey::from_seed(&[seed; 32])
            .public()
            .to_line("me@laptop")
    }

    fn key(seed: u8) -> PublicKey {
        HostKey::from_seed(&[seed; 32]).public()
    }

    fn ip(text: &str) -> Option<IpAddr> {
        Some(text.parse().unwrap())
    }

    #[test]
    fn plain_lines_comments_and_broken_lines() {
        let text = format!(
            "# keys\n\n{}\nnot a key\n  {}  \nssh-ed25519 AAAA\n",
            line(1),
            line(2)
        );
        let keys = AuthorizedKeys::parse(&text);
        assert_eq!(keys.entries().len(), 2);
        assert_eq!(keys.ignored_lines(), [4, 6]);
        assert_eq!(keys.entries()[0].comment, "me@laptop");
        assert_eq!(keys.entries()[0].restrictions, Restrictions::default());
        assert!(keys.find(&key(2), None).is_some());
        assert!(keys.find(&key(3), None).is_none());
    }

    #[test]
    fn options_are_applied_in_order() {
        let text = format!(
            "restrict {}\nrestrict,pty {}\nNO-PTY,command=\"echo \\\"a, b\\\" \\n\" {}\n\
             no-port-forwarding,no-X11-forwarding {}\n",
            line(1),
            line(2),
            line(3),
            line(4)
        );
        let keys = AuthorizedKeys::parse(&text);
        assert!(keys.ignored_lines().is_empty());
        let r = |i: usize| keys.entries()[i].restrictions.clone();
        assert!(r(0).no_pty && r(0).no_port_forwarding);
        assert!(!r(1).no_pty && r(1).no_port_forwarding);
        assert!(r(2).no_pty && !r(2).no_port_forwarding);
        assert_eq!(r(2).command.as_deref(), Some("echo \"a, b\" \\n"));
        assert!(!r(3).no_pty && r(3).no_port_forwarding);
    }

    #[test]
    fn lines_with_unknown_or_broken_options_are_ignored() {
        for options in [
            "environment=\"A=1\"",
            "cert-authority",
            "permitopen=\"a:1\"",
            "expiry-time=\"20300101\"",
            "no-pty,unknown",
            "command=ls",
            "command=\"ls",
            "command=\"a\",command=\"b\"",
            "from=\"*\",from=\"*\"",
            "no-pty,",
            "no-pty=\"x\"",
        ] {
            let text = format!("{options} {}\n", line(1));
            let keys = AuthorizedKeys::parse(&text);
            assert!(keys.entries().is_empty(), "{options}");
            assert_eq!(keys.ignored_lines(), [1], "{options}");
        }
    }

    #[test]
    fn from_patterns() {
        let check = |list: &str, peer: &str| {
            let text = format!("from=\"{list}\" {}", line(1));
            AuthorizedKeys::parse(&text)
                .find(&key(1), ip(peer))
                .is_some()
        };
        assert!(check("127.0.0.1", "127.0.0.1"));
        assert!(!check("127.0.0.1", "127.0.0.2"));
        assert!(check("192.168.1.*", "192.168.1.200"));
        assert!(!check("192.168.1.?", "192.168.1.20"));
        assert!(check("10.0.0.0/8", "10.9.8.7"));
        assert!(!check("10.0.0.0/8", "11.0.0.1"));
        assert!(!check("!10.0.0.5,10.0.0.0/24", "10.0.0.5"));
        assert!(check("!10.0.0.5,10.0.0.0/24", "10.0.0.6"));
        assert!(!check("!10.0.0.5", "10.0.0.6"));
        assert!(check("fe80::/10", "fe80::1"));
        assert!(!check("fe80::/10", "2001:db8::1"));
        assert!(check("10.0.0.0/8", "::ffff:10.0.0.1"));
        assert!(check("0.0.0.0/0", "203.0.113.9"));
        // Host bits outside the mask are a mistake, nothing may match then.
        assert!(!check("*,!10.0.0.1/8", "203.0.113.9"));
        assert!(!check("laptop.lan", "10.0.0.1"));
    }

    #[test]
    fn from_patterns_that_cannot_be_judged_allow_nothing() {
        let check = |list: &str, peer: &str| {
            let text = format!("from=\"{list}\" {}", line(1));
            AuthorizedKeys::parse(&text)
                .find(&key(1), ip(peer))
                .is_some()
        };
        // No names are looked up, so nobody knows whether this peer is the
        // host that is forbidden.
        assert!(!check("!bad.example.com,*", "203.0.113.9"));
        assert!(!check("!*.example.com,10.0.0.*", "10.0.0.1"));
        assert!(!check("!localhost,*", "127.0.0.1"));
        // A name that only allows is simply never matched.
        assert!(check("laptop.lan,10.0.0.1", "10.0.0.1"));
    }

    #[test]
    fn from_addresses_written_another_way_still_count() {
        let check = |list: &str, peer: &str| {
            let text = format!("from=\"{list}\" {}", line(1));
            AuthorizedKeys::parse(&text)
                .find(&key(1), ip(peer))
                .is_some()
        };
        assert!(!check("!2001:db8:0:0:0:0:0:1,*", "2001:db8::1"));
        assert!(!check("!2001:0DB8::0001,*", "2001:db8::1"));
        assert!(check("2001:db8:0::1", "2001:db8::1"));
        assert!(!check("!::ffff:10.0.0.1,*", "10.0.0.1"));
        assert!(check("!fe80::*,*", "2001:db8::1"));
        assert!(!check("!fe80::*,*", "fe80::7"));
    }

    #[test]
    fn unknown_address_never_passes_from() {
        let text = format!("from=\"*\" {}\n{}", line(1), line(2));
        let keys = AuthorizedKeys::parse(&text);
        assert!(keys.find(&key(1), None).is_none());
        assert!(keys.find(&key(2), None).is_some());
    }

    #[test]
    fn second_line_for_the_same_key_is_tried() {
        let text = format!("from=\"10.0.0.1\",no-pty {0}\n{0}", line(1));
        let keys = AuthorizedKeys::parse(&text);
        assert!(
            keys.find(&key(1), ip("10.0.0.1"))
                .unwrap()
                .restrictions
                .no_pty
        );
        assert!(
            !keys
                .find(&key(1), ip("10.0.0.2"))
                .unwrap()
                .restrictions
                .no_pty
        );
    }

    #[test]
    fn many_stars_finish_quickly() {
        assert!(!wildcard(b"*a*a*a*a*a*a*a*a*a*a*b", &[b'a'; 4000]));
    }
}
