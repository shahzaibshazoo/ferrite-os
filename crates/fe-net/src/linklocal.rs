//! Choosing and defending a 169.254 address (RFC 3927). A state machine
//! without input or output of its own, so it can be tested alone.

use alloc::vec::Vec;
use core::net::Ipv4Addr;

use crate::port::{ARP_REQUEST, Arp};

const SECOND: u64 = 1_000_000;
/// Longest random wait before the first probe.
const PROBE_WAIT: u64 = SECOND;
const PROBE_NUM: u8 = 3;
const PROBE_MIN: u64 = SECOND;
const PROBE_MAX: u64 = 2 * SECOND;
const ANNOUNCE_WAIT: u64 = 2 * SECOND;
const ANNOUNCE_NUM: u8 = 2;
const ANNOUNCE_INTERVAL: u64 = 2 * SECOND;
const MAX_CONFLICTS: u32 = 10;
const RATE_LIMIT_INTERVAL: u64 = 60 * SECOND;
const DEFEND_INTERVAL: u64 = 10 * SECOND;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    /// Send this ARP message to everybody.
    Send(Arp),
    /// The address is ours from now on.
    Claim(Ipv4Addr),
    /// Somebody else has the address, stop using it.
    Lose,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Off,
    Probing { sent: u8 },
    Announcing { sent: u8 },
    Bound,
}

pub(crate) struct LinkLocal {
    mac: [u8; 6],
    random: u64,
    phase: Phase,
    /// Counts the candidates tried, so that each conflict moves to a new one.
    attempt: u32,
    conflicts: u32,
    next_at: u64,
    defended_at: Option<u64>,
}

/// The n-th address this card tries. It depends only on the hardware address,
/// so a machine usually gets the same one every time.
pub(crate) fn candidate(mac: [u8; 6], attempt: u32) -> Ipv4Addr {
    // FNV-1a over the address and the attempt.
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for b in mac.into_iter().chain(attempt.to_le_bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    // The first and last 256 addresses of the range are reserved.
    let n = 256 + (h % (254 * 256)) as u32;
    Ipv4Addr::new(169, 254, (n >> 8) as u8, n as u8)
}

impl LinkLocal {
    pub fn new(mac: [u8; 6], seed: u64) -> LinkLocal {
        LinkLocal {
            mac,
            random: seed | 1,
            phase: Phase::Off,
            attempt: 0,
            conflicts: 0,
            next_at: 0,
            defended_at: None,
        }
    }

    pub fn active(&self) -> bool {
        self.phase != Phase::Off
    }

    /// When [`LinkLocal::tick`] wants to run.
    pub fn deadline(&self) -> Option<u64> {
        match self.phase {
            Phase::Off | Phase::Bound => None,
            _ => Some(self.next_at),
        }
    }

    fn jitter(&mut self, span: u64) -> u64 {
        // xorshift, only used to spread probes of several machines apart.
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random % (span + 1)
    }

    fn address(&self) -> Ipv4Addr {
        candidate(self.mac, self.attempt)
    }

    pub fn start(&mut self, now: u64) {
        self.phase = Phase::Probing { sent: 0 };
        self.defended_at = None;
        let wait = if self.conflicts >= MAX_CONFLICTS {
            RATE_LIMIT_INTERVAL
        } else {
            0
        };
        self.next_at = now + wait + self.jitter(PROBE_WAIT);
    }

    pub fn stop(&mut self) {
        self.phase = Phase::Off;
    }

    fn request(&self, sender_ip: Ipv4Addr, target_ip: Ipv4Addr) -> Action {
        Action::Send(Arp {
            operation: ARP_REQUEST,
            sender_mac: self.mac,
            sender_ip,
            target_mac: [0; 6],
            target_ip,
        })
    }

    pub fn tick(&mut self, now: u64, out: &mut Vec<Action>) {
        if matches!(self.phase, Phase::Off | Phase::Bound) || now < self.next_at {
            return;
        }
        let ip = self.address();
        match self.phase {
            Phase::Probing { sent } if sent < PROBE_NUM => {
                out.push(self.request(Ipv4Addr::UNSPECIFIED, ip));
                let sent = sent + 1;
                self.phase = Phase::Probing { sent };
                self.next_at = now
                    + if sent < PROBE_NUM {
                        PROBE_MIN + self.jitter(PROBE_MAX - PROBE_MIN)
                    } else {
                        ANNOUNCE_WAIT
                    };
            }
            Phase::Probing { .. } => {
                // Nobody objected.
                self.conflicts = 0;
                out.push(Action::Claim(ip));
                out.push(self.request(ip, ip));
                self.phase = Phase::Announcing { sent: 1 };
                self.next_at = now + ANNOUNCE_INTERVAL;
            }
            Phase::Announcing { sent } => {
                out.push(self.request(ip, ip));
                let sent = sent + 1;
                if sent >= ANNOUNCE_NUM {
                    self.phase = Phase::Bound;
                } else {
                    self.phase = Phase::Announcing { sent };
                    self.next_at = now + ANNOUNCE_INTERVAL;
                }
            }
            Phase::Off | Phase::Bound => {}
        }
    }

    /// Look at an ARP message from the wire for signs that somebody else uses
    /// or wants the address.
    pub fn on_arp(&mut self, now: u64, arp: &Arp, out: &mut Vec<Action>) {
        if self.phase == Phase::Off || arp.sender_mac == self.mac {
            return;
        }
        let ip = self.address();
        let claimed = arp.sender_ip == ip;
        let probing = matches!(self.phase, Phase::Probing { .. });
        let probed = probing && arp.sender_ip.is_unspecified() && arp.target_ip == ip;
        if !claimed && !probed {
            return;
        }
        if !probing {
            // Defend once. A second conflict shortly after means the other
            // side does not give up, so we do.
            let recently = self
                .defended_at
                .is_some_and(|t| now.saturating_sub(t) < DEFEND_INTERVAL);
            if !recently {
                self.defended_at = Some(now);
                out.push(self.request(ip, ip));
                return;
            }
            out.push(Action::Lose);
        }
        self.attempt = self.attempt.wrapping_add(1);
        self.conflicts = self.conflicts.saturating_add(1);
        self.start(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const OTHER: [u8; 6] = [2, 0, 0, 0, 0, 2];

    /// Tick at every deadline until the machine rests, and collect what it did
    /// with the time of each step.
    fn run(ll: &mut LinkLocal) -> Vec<(u64, Action)> {
        let mut log = Vec::new();
        while let Some(t) = ll.deadline() {
            let mut out = Vec::new();
            ll.tick(t, &mut out);
            log.extend(out.into_iter().map(|a| (t, a)));
        }
        log
    }

    fn message(sender_mac: [u8; 6], sender_ip: Ipv4Addr, target_ip: Ipv4Addr) -> Arp {
        Arp {
            operation: ARP_REQUEST,
            sender_mac,
            sender_ip,
            target_mac: [0; 6],
            target_ip,
        }
    }

    #[test]
    fn candidates_avoid_the_reserved_ranges() {
        for i in 0..2000 {
            let a = candidate(MAC, i).octets();
            assert_eq!(&a[..2], &[169, 254]);
            assert!((1..=254).contains(&a[2]), "{a:?}");
        }
        assert_eq!(candidate(MAC, 0), candidate(MAC, 0));
        assert_ne!(candidate(MAC, 0), candidate(MAC, 1));
        assert_ne!(candidate(MAC, 0), candidate(OTHER, 0));
    }

    #[test]
    fn three_probes_then_two_announcements() {
        let mut ll = LinkLocal::new(MAC, 7);
        ll.start(0);
        let ip = candidate(MAC, 0);
        let log = run(&mut ll);
        let probe = message(MAC, Ipv4Addr::UNSPECIFIED, ip);
        let announce = message(MAC, ip, ip);
        let actions: Vec<Action> = log.iter().map(|(_, a)| *a).collect();
        assert_eq!(
            actions,
            [
                Action::Send(probe),
                Action::Send(probe),
                Action::Send(probe),
                Action::Claim(ip),
                Action::Send(announce),
                Action::Send(announce),
            ]
        );
        assert!(log[0].0 <= PROBE_WAIT);
        for w in log[..3].windows(2) {
            let gap = w[1].0 - w[0].0;
            assert!((PROBE_MIN..=PROBE_MAX).contains(&gap), "{gap}");
        }
        assert_eq!(log[3].0 - log[2].0, ANNOUNCE_WAIT);
        assert_eq!(log[5].0 - log[4].0, ANNOUNCE_INTERVAL);
    }

    #[test]
    fn a_conflict_while_probing_moves_on() {
        for theirs in [
            message(OTHER, candidate(MAC, 0), Ipv4Addr::new(169, 254, 1, 1)),
            message(OTHER, Ipv4Addr::UNSPECIFIED, candidate(MAC, 0)),
        ] {
            let mut ll = LinkLocal::new(MAC, 7);
            ll.start(0);
            let mut out = Vec::new();
            ll.on_arp(10, &theirs, &mut out);
            assert!(out.is_empty());
            let claimed = run(&mut ll).into_iter().find_map(|(_, a)| match a {
                Action::Claim(ip) => Some(ip),
                _ => None,
            });
            assert_eq!(claimed, Some(candidate(MAC, 1)));
        }
    }

    #[test]
    fn own_and_unrelated_messages_are_ignored() {
        let mut ll = LinkLocal::new(MAC, 7);
        ll.start(0);
        let ip = candidate(MAC, 0);
        let mut out = Vec::new();
        ll.on_arp(1, &message(MAC, ip, ip), &mut out);
        ll.on_arp(1, &message(OTHER, candidate(OTHER, 0), ip), &mut out);
        assert!(out.is_empty());
        assert!(run(&mut ll).iter().any(|(_, a)| *a == Action::Claim(ip)));
    }

    #[test]
    fn defends_once_then_gives_up() {
        let mut ll = LinkLocal::new(MAC, 7);
        ll.start(0);
        run(&mut ll);
        let ip = candidate(MAC, 0);
        let theirs = message(OTHER, ip, ip);
        let mut out = Vec::new();
        ll.on_arp(100 * SECOND, &theirs, &mut out);
        assert_eq!(out, [Action::Send(message(MAC, ip, ip))]);
        // Long after, one more defence is fine.
        out.clear();
        ll.on_arp(200 * SECOND, &theirs, &mut out);
        assert_eq!(out.len(), 1);
        assert_ne!(out[0], Action::Lose);
        out.clear();
        ll.on_arp(201 * SECOND, &theirs, &mut out);
        assert_eq!(out, [Action::Lose]);
        assert!(
            run(&mut ll)
                .iter()
                .any(|(_, a)| *a == Action::Claim(candidate(MAC, 1)))
        );
    }

    #[test]
    fn many_conflicts_slow_it_down() {
        let mut ll = LinkLocal::new(MAC, 7);
        ll.start(0);
        let mut out = Vec::new();
        for i in 0..MAX_CONFLICTS {
            let theirs = message(OTHER, candidate(MAC, i), candidate(MAC, i));
            ll.on_arp(u64::from(i), &theirs, &mut out);
        }
        assert!(ll.deadline().unwrap() >= RATE_LIMIT_INTERVAL);
    }
}
