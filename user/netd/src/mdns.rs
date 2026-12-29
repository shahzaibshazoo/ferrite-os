//! Pure-Rust RFC 6762 / RFC 6763 Multicast DNS and DNS-SD responder.
//!
//! Answers queries for `<HOSTNAME>.local`, announces `_ssh._tcp` and `_rfb._tcp`
//! when those services are running, probes before claiming a name, resolves
//! conflicts by appending `-2`, `-3`, ... and follows address and hostname
//! changes cleanly. Every incoming datagram is treated as hostile.

use core::net::{Ipv4Addr, SocketAddrV4};

use fe_ulib::abi::net::{SOCK_STREAM, TcpState};
use fe_ulib::abi::sys::text;
use fe_ulib::collections::BTreeMap;
use fe_ulib::prelude::*;

use crate::config::{MdnsSettings, sanitize_mdns_label};
use crate::sys_if::NetSystem;

/// Standard IPv4 mDNS multicast group address (RFC 6762).
pub const MDNS_MULTICAST_IP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
/// Required IP TTL for outgoing mDNS packets (RFC 6762 section 11).
pub const MDNS_TTL: u32 = 255;

/// DNS record types handled by `netd`.
pub const TYPE_A: u16 = 1;
/// Pointer record (DNS-SD enumeration).
pub const TYPE_PTR: u16 = 12;
/// Text record (DNS-SD metadata).
pub const TYPE_TXT: u16 = 16;
/// IPv6 host address (answered negatively with NSEC on IPv4-only Ferrite).
pub const TYPE_AAAA: u16 = 28;
/// Service locator record.
pub const TYPE_SRV: u16 = 33;
/// Negative caching record.
pub const TYPE_NSEC: u16 = 47;
/// Wildcard query type.
pub const TYPE_ANY: u16 = 255;

const CLASS_IN: u16 = 1;
const TOP_BIT: u16 = 0x8000;
const DNS_HEADER_LEN: usize = 12;
const NAME_WIRE_MAX: usize = 255;
const MAX_INBOUND_LEN: usize = 9000;
const MAX_OUTBOUND_LEN: usize = 1472;
const MAX_QUESTIONS: usize = 64;
const MAX_RECORDS: usize = 128;
const LEGACY_UNICAST_TTL: u32 = 10;
const PROBE_INTERVAL_NS: u64 = 250_000_000; // 250 ms (RFC 6762 section 8.1)
const NS_PER_SEC: u64 = 1_000_000_000;
const ANNOUNCE_INTERVAL_NS: u64 = 1_000_000_000; // 1 s (RFC 6762 section 8.3)
const MAX_CONFLICT_SUFFIX: u32 = 99;
/// RFC 6762 section 6: minimum interval between multicast repeats of the same record (1 s).
const MULTICAST_REPEAT_INTERVAL_NS: u64 = NS_PER_SEC;
/// Token-bucket burst capacity for unicast / legacy-unicast mDNS replies.
const UNICAST_BUCKET_CAPACITY: u32 = 20;
/// Token-bucket refill interval for unicast replies (10 replies/s sustained).
const UNICAST_REFILL_INTERVAL_NS: u64 = 100_000_000;
/// RFC 6762 section 8.1: conflict burst window (10 s).
const CONFLICT_WINDOW_NS: u64 = 10 * NS_PER_SEC;
/// RFC 6762 section 8.1: conflict burst count triggering cooldown.
const CONFLICT_BURST_LIMIT: usize = 15;
/// RFC 6762 section 8.1: minimum probe cooldown after 15 conflicts in 10 s (5 s).
const CONFLICT_COOLDOWN_NS: u64 = 5 * NS_PER_SEC;

const SERVICES_META_NAME: &str = "_services._dns-sd._udp.local";
const SSH_SERVICE_TYPE: &str = "_ssh._tcp.local";
const RFB_SERVICE_TYPE: &str = "_rfb._tcp.local";

/// Canonical wire-form DNS name: length-prefixed lowercase ASCII labels ending in 0.
pub type WireName = Vec<u8>;

/// Encode a dotted domain name into canonical lowercase DNS wire format.
pub fn encode_name(name: &str) -> Option<WireName> {
    let trimmed = name.strip_suffix('.').unwrap_or(name);
    if trimmed.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() + 2);
    for label in trimmed.split('.') {
        if !(1..=63).contains(&label.len()) || !label.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        out.push(label.len() as u8);
        out.extend(label.bytes().map(|b| b.to_ascii_lowercase()));
    }
    out.push(0);
    (out.len() <= NAME_WIRE_MAX).then_some(out)
}

fn read_u16(msg: &[u8], at: usize) -> Option<u16> {
    let b = msg.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn read_u32(msg: &[u8], at: usize) -> Option<u32> {
    let b = msg.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Safely decode a compressed DNS name from an untrusted message.
///
/// Compression pointers must always jump strictly before `lowest`, guaranteeing
/// termination with zero chance of pointer loops.
pub fn decode_name(msg: &[u8], start: usize) -> Option<(WireName, usize)> {
    let mut out = Vec::new();
    let mut at = start;
    let mut end: Option<usize> = None;
    let mut lowest = start;

    loop {
        let len = *msg.get(at)?;
        match len & 0xC0 {
            0x00 if len == 0 => {
                out.push(0);
                return Some((out, end.unwrap_or(at + 1)));
            }
            0x00 => {
                let next = at.checked_add(1)?.checked_add(usize::from(len))?;
                let label = msg.get(at + 1..next)?;
                if out.len() + label.len() + 2 > NAME_WIRE_MAX {
                    return None;
                }
                out.push(len);
                out.extend(label.iter().map(u8::to_ascii_lowercase));
                at = next;
            }
            0xC0 => {
                let target = usize::from(read_u16(msg, at)? & 0x3FFF);
                if target < DNS_HEADER_LEN || target >= lowest || target >= msg.len() {
                    return None;
                }
                end.get_or_insert(at + 2);
                lowest = target;
                at = target;
            }
            _ => return None,
        }
    }
}

/// Decoded DNS question section entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DnsQuestion {
    /// Lowercase canonical wire name.
    pub name: WireName,
    /// Query type (`TYPE_A`, `TYPE_PTR`, `TYPE_SRV`, `TYPE_TXT`, `TYPE_ANY`, ...).
    pub qtype: u16,
    /// Query class with top QU bit masked off.
    pub qclass: u16,
    /// RFC 6762 QU (unicast response requested) bit.
    pub unicast_response: bool,
}

/// Decoded DNS resource record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DnsRecord {
    /// Owner wire name.
    pub name: WireName,
    /// Record type.
    pub rtype: u16,
    /// Record class with cache-flush bit masked off.
    pub rclass: u16,
    /// RFC 6762 cache-flush bit.
    pub cache_flush: bool,
    /// Time to live in seconds.
    pub ttl: u32,
    /// Raw RDATA bytes (uncompressed for PTR/SRV when decoded).
    pub rdata: Vec<u8>,
}

/// Decoded incoming DNS/mDNS packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DnsMessage {
    /// Message identifier.
    pub id: u16,
    /// True if QR bit is set (response); false if query.
    pub is_response: bool,
    /// Opcode (`0` = standard query).
    pub opcode: u8,
    /// Questions section.
    pub questions: Vec<DnsQuestion>,
    /// Answer section (known answers in queries, answers in responses).
    pub answers: Vec<DnsRecord>,
    /// Authority section (proposed records in mDNS probes).
    pub authorities: Vec<DnsRecord>,
}

impl DnsMessage {
    /// Parse an untrusted DNS/mDNS packet with strict length, count and pointer bounds.
    pub fn parse(msg: &[u8]) -> Option<Self> {
        if msg.len() < DNS_HEADER_LEN || msg.len() > MAX_INBOUND_LEN {
            return None;
        }
        let id = read_u16(msg, 0)?;
        let flags = read_u16(msg, 2)?;
        let qdcount = usize::from(read_u16(msg, 4)?);
        let ancount = usize::from(read_u16(msg, 6)?);
        let nscount = usize::from(read_u16(msg, 8)?);
        let arcount = usize::from(read_u16(msg, 10)?);

        let is_response = flags & 0x8000 != 0;
        let opcode = ((flags >> 11) & 0x0F) as u8;
        if opcode != 0 {
            return None;
        }
        if qdcount > MAX_QUESTIONS
            || ancount.saturating_add(nscount).saturating_add(arcount) > MAX_RECORDS
        {
            return None;
        }

        let mut at = DNS_HEADER_LEN;
        let mut questions = Vec::with_capacity(qdcount);
        for _ in 0..qdcount {
            let (name, next) = decode_name(msg, at)?;
            let qtype = read_u16(msg, next)?;
            let raw_class = read_u16(msg, next + 2)?;
            questions.push(DnsQuestion {
                name,
                qtype,
                qclass: raw_class & !TOP_BIT,
                unicast_response: raw_class & TOP_BIT != 0,
            });
            at = next + 4;
        }

        let mut answers = Vec::with_capacity(ancount);
        for _ in 0..ancount {
            let (rec, next) = parse_record(msg, at)?;
            answers.push(rec);
            at = next;
        }

        let mut authorities = Vec::with_capacity(nscount);
        for _ in 0..nscount {
            let (rec, next) = parse_record(msg, at)?;
            authorities.push(rec);
            at = next;
        }

        // Validate additional records are structurally well-formed too.
        for _ in 0..arcount {
            let (_, next) = parse_record(msg, at)?;
            at = next;
        }

        Some(Self {
            id,
            is_response,
            opcode,
            questions,
            answers,
            authorities,
        })
    }
}

fn parse_record(msg: &[u8], at: usize) -> Option<(DnsRecord, usize)> {
    let (name, at) = decode_name(msg, at)?;
    let rtype = read_u16(msg, at)?;
    let raw_class = read_u16(msg, at + 2)?;
    let ttl = read_u32(msg, at + 4)?;
    let rdlen = usize::from(read_u16(msg, at + 8)?);
    let data_start = at.checked_add(10)?;
    let data_end = data_start.checked_add(rdlen)?;
    let raw_data = msg.get(data_start..data_end)?;

    let rdata = match rtype {
        TYPE_A => {
            if rdlen != 4 {
                return None;
            }
            raw_data.to_vec()
        }
        TYPE_PTR => {
            let (target, end) = decode_name(msg, data_start)?;
            if end != data_end {
                return None;
            }
            target
        }
        TYPE_SRV => {
            if rdlen < 7 {
                return None;
            }
            let (target, end) = decode_name(msg, data_start + 6)?;
            if end != data_end {
                return None;
            }
            let mut expanded = Vec::with_capacity(6 + target.len());
            expanded.extend_from_slice(&raw_data[..6]);
            expanded.extend_from_slice(&target);
            expanded
        }
        _ => raw_data.to_vec(),
    };

    Some((
        DnsRecord {
            name,
            rtype,
            rclass: raw_class & !TOP_BIT,
            cache_flush: raw_class & TOP_BIT != 0,
            ttl,
            rdata,
        },
        data_end,
    ))
}

fn push_record(
    out: &mut Vec<u8>,
    rec: &DnsRecord,
    cache_flush: bool,
    ttl_override: Option<u32>,
) -> bool {
    let needed = rec.name.len() + 10 + rec.rdata.len();
    if out.len() + needed > MAX_OUTBOUND_LEN || rec.rdata.len() > usize::from(u16::MAX) {
        return false;
    }
    out.extend_from_slice(&rec.name);
    out.extend_from_slice(&rec.rtype.to_be_bytes());
    let cls = if cache_flush && rec.cache_flush {
        rec.rclass | TOP_BIT
    } else {
        rec.rclass
    };
    out.extend_from_slice(&cls.to_be_bytes());
    let ttl = ttl_override.unwrap_or(rec.ttl);
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rec.rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(&rec.rdata);
    true
}

/// Encode an authoritative mDNS response packet.
pub fn encode_response(
    id: u16,
    question: Option<&DnsQuestion>,
    answers: &[DnsRecord],
    additionals: &[DnsRecord],
    legacy_unicast: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    // QR = 1, AA = 1 (0x8400).
    let flags: u16 = 0x8400;
    let qd_count: u16 = u16::from(question.is_some());
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&qd_count.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // placeholders for an, ns, ar

    if let Some(q) = question {
        out.extend_from_slice(&q.name);
        out.extend_from_slice(&q.qtype.to_be_bytes());
        out.extend_from_slice(&q.qclass.to_be_bytes());
    }

    let allow_flush = !legacy_unicast;
    let mut an_written: u16 = 0;
    for rec in answers {
        let ttl_override = if legacy_unicast {
            Some(rec.ttl.min(LEGACY_UNICAST_TTL))
        } else {
            None
        };
        if push_record(&mut out, rec, allow_flush, ttl_override) {
            an_written += 1;
        }
    }

    let mut ar_written: u16 = 0;
    for rec in additionals {
        let ttl_override = if legacy_unicast {
            Some(rec.ttl.min(LEGACY_UNICAST_TTL))
        } else {
            None
        };
        if push_record(&mut out, rec, allow_flush, ttl_override) {
            ar_written += 1;
        }
    }

    out[6..8].copy_from_slice(&an_written.to_be_bytes());
    out[10..12].copy_from_slice(&ar_written.to_be_bytes());
    out
}

/// Encode an RFC 6762 section 8.1 probe query carrying our proposed records in Authority.
pub fn encode_probe(questions: &[DnsQuestion], authorities: &[DnsRecord]) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    let qd_count = questions.len() as u16;
    out.extend_from_slice(&0u16.to_be_bytes()); // id = 0
    out.extend_from_slice(&0u16.to_be_bytes()); // flags = query
    out.extend_from_slice(&qd_count.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // an = 0
    out.extend_from_slice(&[0, 0]); // ns placeholder
    out.extend_from_slice(&0u16.to_be_bytes()); // ar = 0

    for q in questions {
        out.extend_from_slice(&q.name);
        out.extend_from_slice(&q.qtype.to_be_bytes());
        let cls = if q.unicast_response {
            q.qclass | TOP_BIT
        } else {
            q.qclass
        };
        out.extend_from_slice(&cls.to_be_bytes());
    }

    let mut ns_written: u16 = 0;
    for rec in authorities {
        if push_record(&mut out, rec, false, None) {
            ns_written += 1;
        }
    }
    out[8..10].copy_from_slice(&ns_written.to_be_bytes());
    out
}

/// Detected running local services advertised over DNS-SD.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActiveServices {
    /// True if `sshd` is running and SSH advertisement is enabled.
    pub ssh: bool,
    /// True if `remoted` is running and RFB advertisement is enabled.
    pub rfb: bool,
}

/// Inspect active sockets and process list to detect whether `sshd` and `remoted` are running.
pub fn detect_running_services(sys: &impl NetSystem, settings: &MdnsSettings) -> ActiveServices {
    let sockets = sys.socket_list().unwrap_or_default();
    let procs = sys.processes().unwrap_or_default();

    let ssh_listening = sockets.iter().any(|s| {
        s.kind == SOCK_STREAM && s.state == TcpState::Listen && s.local.port == settings.ssh_port
    });
    let ssh_proc = procs.iter().any(|p| text(&p.name) == "sshd");

    let rfb_listening = sockets.iter().any(|s| {
        s.kind == SOCK_STREAM && s.state == TcpState::Listen && s.local.port == settings.rfb_port
    });
    let rfb_proc = procs.iter().any(|p| text(&p.name) == "remoted");

    ActiveServices {
        ssh: settings.announce_ssh && (ssh_listening || ssh_proc),
        rfb: settings.announce_rfb && (rfb_listening || rfb_proc),
    }
}

/// Outbound mDNS datagram produced by [`MdnsResponder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdnsSend {
    /// Destination (either `224.0.0.251:5353` or unicast requester).
    pub dest: SocketAddrV4,
    /// Encoded DNS/mDNS packet bytes.
    pub payload: Vec<u8>,
}

/// Current lifecycle state of the mDNS responder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MdnsState {
    /// Disabled or waiting for a usable IPv4 address.
    Idle,
    /// Sending RFC 6762 section 8.1 probe queries before claiming the hostname.
    Probing,
    /// Sending RFC 6762 section 8.3 unsolicited announcements.
    Announcing,
    /// Active and answering queries.
    Running,
}

impl MdnsState {
    /// Short plain state label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Probing => "probing",
            Self::Announcing => "announcing",
            Self::Running => "running",
        }
    }
}

/// Summary status for control socket inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdnsStatus {
    /// Whether mDNS responder is enabled.
    pub enabled: bool,
    /// Current lifecycle state.
    pub state: MdnsState,
    /// Active `.local` FQDN (for example `ferrite.local` or `ferrite-2.local`).
    pub fqdn: String,
    /// Currently advertised IPv4 address.
    pub ip: Option<Ipv4Addr>,
    /// Active DNS-SD services.
    pub services: ActiveServices,
    /// Total conflicts handled by suffix renaming.
    pub conflicts: u64,
    /// Total queries answered.
    pub queries_answered: u64,
    /// Total malformed packets dropped.
    pub malformed_packets: u64,
}

/// RFC 6762 / RFC 6763 Multicast DNS responder state machine.
#[derive(Clone, Debug)]
pub struct MdnsResponder {
    settings: MdnsSettings,
    base_label: String,
    conflict_suffix: u32,
    ip: Option<Ipv4Addr>,
    prefix: u8,
    services: ActiveServices,
    state: MdnsState,
    step: u8,
    next_timer_ns: Option<u64>,
    conflicts: u64,
    queries_answered: u64,
    malformed_packets: u64,
    last_multicast_ns: BTreeMap<(WireName, u16, Vec<u8>), u64>,
    unicast_tokens: u32,
    unicast_last_refill_ns: u64,
    recent_conflicts_ns: Vec<u64>,
    conflict_cooldown_until_ns: u64,
}

impl MdnsResponder {
    /// Create a new mDNS responder for `hostname`.
    pub fn new(settings: MdnsSettings, hostname: &str) -> Self {
        Self {
            settings,
            base_label: sanitize_mdns_label(hostname),
            conflict_suffix: 0,
            ip: None,
            prefix: 24,
            services: ActiveServices::default(),
            state: MdnsState::Idle,
            step: 0,
            next_timer_ns: None,
            conflicts: 0,
            queries_answered: 0,
            malformed_packets: 0,
            last_multicast_ns: BTreeMap::new(),
            unicast_tokens: UNICAST_BUCKET_CAPACITY,
            unicast_last_refill_ns: 0,
            recent_conflicts_ns: Vec::new(),
            conflict_cooldown_until_ns: 0,
        }
    }

    /// Multicast group destination (`224.0.0.251:<port>`).
    pub fn multicast_dest(&self) -> SocketAddrV4 {
        SocketAddrV4::new(MDNS_MULTICAST_IP, self.settings.port)
    }

    /// Active single host label (with conflict suffix `-2`, `-3`, ... if renamed).
    pub fn active_label(&self) -> String {
        if self.conflict_suffix == 0 {
            self.base_label.clone()
        } else {
            let suffix = format!("-{}", self.conflict_suffix + 1);
            let max_base = 63usize.saturating_sub(suffix.len());
            let mut base = self.base_label.clone();
            if base.len() > max_base {
                base.truncate(max_base);
                while base.ends_with('-') {
                    base.pop();
                }
            }
            if base.is_empty() {
                base.push_str("ferrite");
            }
            format!("{base}{suffix}")
        }
    }

    /// Active `.local` fully qualified domain name (for example `ferrite.local`).
    pub fn fqdn(&self) -> String {
        format!("{}.local", self.active_label())
    }

    /// Current responder state.
    #[cfg(test)]
    pub fn state(&self) -> MdnsState {
        self.state
    }

    /// Status summary for control socket reporting.
    pub fn status(&self) -> MdnsStatus {
        MdnsStatus {
            enabled: self.settings.enabled,
            state: self.state,
            fqdn: self.fqdn(),
            ip: self.ip,
            services: self.services,
            conflicts: self.conflicts,
            queries_answered: self.queries_answered,
            malformed_packets: self.malformed_packets,
        }
    }

    /// Next monotonic timer deadline (ns), if probing or announcing.
    pub fn next_deadline_ns(&self) -> Option<u64> {
        if !self.settings.enabled {
            return None;
        }
        self.next_timer_ns
    }

    /// Update responder settings on config reload.
    pub fn update_settings(&mut self, settings: MdnsSettings, now_ns: u64) -> Vec<MdnsSend> {
        let was_enabled = self.settings.enabled;
        self.settings = settings;
        if !self.settings.enabled {
            let mut out = Vec::new();
            if was_enabled && let Some(bye) = self.build_goodbye() {
                out.push(bye);
            }
            self.state = MdnsState::Idle;
            self.next_timer_ns = None;
            return out;
        }
        if self.ip.is_some() && matches!(self.state, MdnsState::Idle) {
            self.start_probing(now_ns);
        }
        Vec::new()
    }

    /// Follow IPv4 address changes on the primary interface (default `/24` on-link prefix).
    #[cfg(test)]
    pub fn set_address(&mut self, new_ip: Option<Ipv4Addr>, now_ns: u64) -> Vec<MdnsSend> {
        self.set_address_with_prefix(new_ip, 24, now_ns)
    }

    /// Follow IPv4 address and subnet prefix changes on the primary interface.
    pub fn set_address_with_prefix(
        &mut self,
        new_ip: Option<Ipv4Addr>,
        prefix: u8,
        now_ns: u64,
    ) -> Vec<MdnsSend> {
        let valid_prefix = if (1..=32).contains(&prefix) {
            prefix
        } else {
            24
        };
        if new_ip == self.ip {
            self.prefix = valid_prefix;
            return Vec::new();
        }
        let mut sends = Vec::new();
        if self.settings.enabled
            && self.ip.is_some()
            && matches!(self.state, MdnsState::Running | MdnsState::Announcing)
            && let Some(bye) = self.build_goodbye()
        {
            sends.push(bye);
        }
        self.ip = new_ip;
        self.prefix = valid_prefix;
        self.last_multicast_ns.clear();
        if !self.settings.enabled || self.ip.is_none() {
            self.state = MdnsState::Idle;
            self.next_timer_ns = None;
            return sends;
        }
        if matches!(self.state, MdnsState::Running | MdnsState::Announcing) {
            // Hostname already claimed: announce new IP immediately with cache-flush.
            self.start_announcing(now_ns);
        } else {
            self.start_probing(now_ns);
        }
        sends
    }

    /// Follow system hostname changes.
    pub fn set_base_hostname(&mut self, hostname: &str, now_ns: u64) -> Vec<MdnsSend> {
        let label = sanitize_mdns_label(hostname);
        if label == self.base_label {
            return Vec::new();
        }
        let mut sends = Vec::new();
        if self.settings.enabled
            && self.ip.is_some()
            && matches!(self.state, MdnsState::Running | MdnsState::Announcing)
            && let Some(bye) = self.build_goodbye()
        {
            sends.push(bye);
        }
        self.base_label = label;
        self.conflict_suffix = 0;
        if self.settings.enabled && self.ip.is_some() {
            self.start_probing(now_ns);
        }
        sends
    }

    /// Update the set of running local services (`sshd`, `remoted`).
    ///
    /// Announces newly started services and sends TTL=0 goodbye packets for
    /// stopped services.
    pub fn set_services(&mut self, new_services: ActiveServices, now_ns: u64) -> Vec<MdnsSend> {
        if new_services == self.services {
            return Vec::new();
        }
        let old = self.services;
        let mut sends = Vec::new();
        if self.settings.enabled
            && self.ip.is_some()
            && matches!(self.state, MdnsState::Running | MdnsState::Announcing)
        {
            // Send goodbye for any service that stopped.
            let mut bye_recs = Vec::new();
            if old.ssh && !new_services.ssh {
                self.push_service_records(
                    &mut bye_recs,
                    SSH_SERVICE_TYPE,
                    self.settings.ssh_port,
                    0,
                );
            }
            if old.rfb && !new_services.rfb {
                self.push_service_records(
                    &mut bye_recs,
                    RFB_SERVICE_TYPE,
                    self.settings.rfb_port,
                    0,
                );
            }
            if !bye_recs.is_empty() {
                sends.push(MdnsSend {
                    dest: self.multicast_dest(),
                    payload: encode_response(0, None, &bye_recs, &[], false),
                });
            }
        }
        self.services = new_services;
        if self.settings.enabled
            && self.ip.is_some()
            && matches!(self.state, MdnsState::Running)
            && ((new_services.ssh && !old.ssh) || (new_services.rfb && !old.rfb))
        {
            self.start_announcing(now_ns);
        }
        sends
    }

    /// Force an unsolicited multicast announcement of all active records.
    pub fn force_announce(&mut self, now_ns: u64) -> Vec<MdnsSend> {
        if !self.settings.enabled || self.ip.is_none() {
            return Vec::new();
        }
        if matches!(self.state, MdnsState::Running | MdnsState::Announcing) {
            self.start_announcing(now_ns);
            return self.tick(now_ns);
        }
        Vec::new()
    }

    /// Build RFC 6762 section 10.1 Goodbye packet (`TTL = 0`) for clean shutdown.
    pub fn build_goodbye(&self) -> Option<MdnsSend> {
        if !self.settings.enabled || self.ip.is_none() {
            return None;
        }
        let recs = self.all_announcement_records(true);
        if recs.is_empty() {
            return None;
        }
        Some(MdnsSend {
            dest: self.multicast_dest(),
            payload: encode_response(0, None, &recs, &[], false),
        })
    }

    /// Advance probe and announcement timers.
    pub fn tick(&mut self, now_ns: u64) -> Vec<MdnsSend> {
        if !self.settings.enabled || self.ip.is_none() {
            return Vec::new();
        }
        let Some(due) = self.next_timer_ns else {
            return Vec::new();
        };
        if now_ns < due {
            return Vec::new();
        }

        let mut sends = Vec::new();
        match self.state {
            MdnsState::Idle | MdnsState::Running => {
                self.next_timer_ns = None;
            }
            MdnsState::Probing => {
                if self.step < 3 {
                    if let Some(probe) = self.build_probe_packet() {
                        sends.push(MdnsSend {
                            dest: self.multicast_dest(),
                            payload: probe,
                        });
                    }
                    self.step += 1;
                    self.next_timer_ns = Some(now_ns.saturating_add(PROBE_INTERVAL_NS));
                } else {
                    self.start_announcing(now_ns);
                    sends.extend(self.tick(now_ns));
                }
            }
            MdnsState::Announcing => {
                let recs = self.all_announcement_records(false);
                if !recs.is_empty() {
                    sends.push(MdnsSend {
                        dest: self.multicast_dest(),
                        payload: encode_response(0, None, &recs, &[], false),
                    });
                }
                self.step += 1;
                if self.step >= 2 {
                    self.state = MdnsState::Running;
                    self.next_timer_ns = None;
                } else {
                    self.next_timer_ns = Some(now_ns.saturating_add(ANNOUNCE_INTERVAL_NS));
                }
            }
        }
        sends
    }

    /// Handle an incoming untrusted mDNS UDP datagram.
    pub fn handle_packet(&mut self, from: SocketAddrV4, buf: &[u8], now_ns: u64) -> Vec<MdnsSend> {
        if !self.settings.enabled {
            return Vec::new();
        }
        let Some(our_ip) = self.ip else {
            return Vec::new();
        };
        // RFC 6762 section 11: ignore off-link sources for both queries and conflict notices.
        if !is_on_link(*from.ip(), our_ip, self.prefix) {
            return Vec::new();
        }
        let Some(msg) = DnsMessage::parse(buf) else {
            self.malformed_packets = self.malformed_packets.saturating_add(1);
            return Vec::new();
        };
        let Some(our_host_wire) = encode_name(&self.fqdn()) else {
            return Vec::new();
        };

        // 1. Conflict detection on responses (RFC 6762 section 9).
        if msg.is_response {
            let conflicting = msg.answers.iter().any(|r| {
                r.rtype == TYPE_A
                    && r.rclass == CLASS_IN
                    && r.ttl > 0
                    && r.name == our_host_wire
                    && r.rdata != our_ip.octets()
            });
            if conflicting {
                return self.handle_conflict(now_ns);
            }
            return Vec::new();
        }

        // 2. Simultaneous probe tie-breaking (RFC 6762 section 8.2).
        if matches!(self.state, MdnsState::Probing) {
            let lost_tiebreak = msg.authorities.iter().any(|r| {
                r.rtype == TYPE_A
                    && r.rclass == CLASS_IN
                    && r.name == our_host_wire
                    && r.rdata.len() == 4
                    && r.rdata.as_slice() > our_ip.octets().as_slice()
            });
            if lost_tiebreak {
                return self.handle_conflict(now_ns);
            }
            // Do not answer queries while still probing.
            return Vec::new();
        }

        if !matches!(self.state, MdnsState::Running | MdnsState::Announcing) {
            return Vec::new();
        }

        // 3. Answer matching questions.
        let legacy_unicast = from.port() != self.settings.port;
        let mut unicast_answers: Vec<DnsRecord> = Vec::new();
        let mut unicast_additionals: Vec<DnsRecord> = Vec::new();
        let mut multicast_answers: Vec<DnsRecord> = Vec::new();
        let mut multicast_additionals: Vec<DnsRecord> = Vec::new();
        let mut legacy_question: Option<DnsQuestion> = None;

        for q in &msg.questions {
            if q.qclass != CLASS_IN && q.qclass != TYPE_ANY {
                continue;
            }
            let (ans, add) = self.records_for_question(q, our_ip, &our_host_wire);
            if ans.is_empty() {
                continue;
            }
            if legacy_unicast {
                if legacy_question.is_none() {
                    legacy_question = Some(q.clone());
                }
                push_dedup(&mut unicast_answers, ans);
                push_dedup(&mut unicast_additionals, add);
            } else if q.unicast_response {
                push_dedup(&mut unicast_answers, ans);
                push_dedup(&mut unicast_additionals, add);
            } else {
                // Known-Answer Suppression (RFC 6762 section 7.1).
                let filtered: Vec<DnsRecord> = ans
                    .into_iter()
                    .filter(|rec| !is_known_answer(rec, &msg.answers))
                    .collect();
                if !filtered.is_empty() {
                    push_dedup(&mut multicast_answers, filtered);
                    push_dedup(&mut multicast_additionals, add);
                }
            }
        }

        let mut sends = Vec::new();
        if !unicast_answers.is_empty() && self.consume_unicast_token(now_ns) {
            self.queries_answered = self.queries_answered.saturating_add(1);
            let id = if legacy_unicast { msg.id } else { 0 };
            let repeat_q = if legacy_unicast && msg.questions.len() == 1 {
                legacy_question.as_ref()
            } else {
                None
            };
            sends.push(MdnsSend {
                dest: from,
                payload: encode_response(
                    id,
                    repeat_q,
                    &unicast_answers,
                    &unicast_additionals,
                    legacy_unicast,
                ),
            });
        }
        if !multicast_answers.is_empty() {
            // RFC 6762 section 6: suppress multicast repeats of any record sent within the last 1 s.
            let due_answers: Vec<DnsRecord> = multicast_answers
                .into_iter()
                .filter(|rec| {
                    let key = (rec.name.clone(), rec.rtype, rec.rdata.clone());
                    self.last_multicast_ns.get(&key).is_none_or(|&last| {
                        now_ns.saturating_sub(last) >= MULTICAST_REPEAT_INTERVAL_NS
                    })
                })
                .collect();
            if !due_answers.is_empty() {
                if self.last_multicast_ns.len() >= 64 {
                    self.last_multicast_ns.retain(|_, &mut last| {
                        now_ns.saturating_sub(last) < MULTICAST_REPEAT_INTERVAL_NS
                    });
                }
                for rec in &due_answers {
                    self.last_multicast_ns
                        .insert((rec.name.clone(), rec.rtype, rec.rdata.clone()), now_ns);
                }
                self.queries_answered = self.queries_answered.saturating_add(1);
                sends.push(MdnsSend {
                    dest: self.multicast_dest(),
                    payload: encode_response(0, None, &due_answers, &multicast_additionals, false),
                });
            }
        }
        sends
    }

    fn consume_unicast_token(&mut self, now_ns: u64) -> bool {
        if self.unicast_last_refill_ns == 0 {
            self.unicast_last_refill_ns = now_ns;
        } else {
            let elapsed = now_ns.saturating_sub(self.unicast_last_refill_ns);
            let ticks = elapsed / UNICAST_REFILL_INTERVAL_NS;
            if ticks > 0 {
                let refill = ticks.min(u64::from(UNICAST_BUCKET_CAPACITY)) as u32;
                self.unicast_tokens = self
                    .unicast_tokens
                    .saturating_add(refill)
                    .min(UNICAST_BUCKET_CAPACITY);
                if self.unicast_tokens == UNICAST_BUCKET_CAPACITY {
                    self.unicast_last_refill_ns = now_ns;
                } else {
                    self.unicast_last_refill_ns = self
                        .unicast_last_refill_ns
                        .saturating_add(ticks.saturating_mul(UNICAST_REFILL_INTERVAL_NS));
                }
            }
        }
        if self.unicast_tokens == 0 {
            return false;
        }
        self.unicast_tokens -= 1;
        true
    }

    fn start_probing(&mut self, now_ns: u64) {
        self.state = MdnsState::Probing;
        self.step = 0;
        self.next_timer_ns = Some(now_ns);
    }

    fn start_announcing(&mut self, now_ns: u64) {
        self.state = MdnsState::Announcing;
        self.step = 0;
        self.next_timer_ns = Some(now_ns);
    }

    fn handle_conflict(&mut self, now_ns: u64) -> Vec<MdnsSend> {
        if now_ns < self.conflict_cooldown_until_ns {
            return Vec::new();
        }
        self.recent_conflicts_ns
            .retain(|&t| now_ns.saturating_sub(t) <= CONFLICT_WINDOW_NS);
        self.recent_conflicts_ns.push(now_ns);

        self.conflicts = self.conflicts.saturating_add(1);
        if self.conflict_suffix < MAX_CONFLICT_SUFFIX {
            self.conflict_suffix += 1;
        } else {
            self.conflict_suffix = 1;
        }
        // RFC 6762 section 8.1: >= 15 conflicts within 10 s -> wait >= 5 s before probing again.
        if self.recent_conflicts_ns.len() >= CONFLICT_BURST_LIMIT {
            let resume_at = now_ns.saturating_add(CONFLICT_COOLDOWN_NS);
            self.conflict_cooldown_until_ns = resume_at;
            self.state = MdnsState::Probing;
            self.step = 0;
            self.next_timer_ns = Some(resume_at);
            return Vec::new();
        }
        self.start_probing(now_ns);
        self.tick(now_ns)
    }

    fn build_probe_packet(&self) -> Option<Vec<u8>> {
        let ip = self.ip?;
        let host_wire = encode_name(&self.fqdn())?;
        let mut questions = vec![DnsQuestion {
            name: host_wire.clone(),
            qtype: TYPE_ANY,
            qclass: CLASS_IN,
            unicast_response: true,
        }];
        let mut authorities = vec![self.host_a_record(&host_wire, ip, self.settings.host_ttl)];

        if self.services.ssh
            && let Some(inst) = encode_name(&format!("{}.{SSH_SERVICE_TYPE}", self.active_label()))
        {
            questions.push(DnsQuestion {
                name: inst.clone(),
                qtype: TYPE_ANY,
                qclass: CLASS_IN,
                unicast_response: true,
            });
            authorities.push(self.srv_record(
                &inst,
                &host_wire,
                self.settings.ssh_port,
                self.settings.service_ttl,
            ));
        }
        if self.services.rfb
            && let Some(inst) = encode_name(&format!("{}.{RFB_SERVICE_TYPE}", self.active_label()))
        {
            questions.push(DnsQuestion {
                name: inst.clone(),
                qtype: TYPE_ANY,
                qclass: CLASS_IN,
                unicast_response: true,
            });
            authorities.push(self.srv_record(
                &inst,
                &host_wire,
                self.settings.rfb_port,
                self.settings.service_ttl,
            ));
        }

        Some(encode_probe(&questions, &authorities))
    }

    fn host_a_record(&self, host_wire: &WireName, ip: Ipv4Addr, ttl: u32) -> DnsRecord {
        DnsRecord {
            name: host_wire.clone(),
            rtype: TYPE_A,
            rclass: CLASS_IN,
            cache_flush: true,
            ttl,
            rdata: ip.octets().to_vec(),
        }
    }

    /// NSEC record indicating only type A exists on this host (no AAAA).
    fn host_nsec_record(&self, host_wire: &WireName, ttl: u32) -> DnsRecord {
        let mut rdata = host_wire.clone();
        // Window block 0, bitmap length 1 byte, bit 1 set (0x40 = TYPE_A).
        rdata.extend_from_slice(&[0x00, 0x01, 0x40]);
        DnsRecord {
            name: host_wire.clone(),
            rtype: TYPE_NSEC,
            rclass: CLASS_IN,
            cache_flush: true,
            ttl,
            rdata,
        }
    }

    fn srv_record(
        &self,
        instance: &WireName,
        host_wire: &WireName,
        port: u16,
        ttl: u32,
    ) -> DnsRecord {
        let mut rdata = Vec::with_capacity(6 + host_wire.len());
        rdata.extend_from_slice(&0u16.to_be_bytes()); // priority
        rdata.extend_from_slice(&0u16.to_be_bytes()); // weight
        rdata.extend_from_slice(&port.to_be_bytes());
        rdata.extend_from_slice(host_wire);
        DnsRecord {
            name: instance.clone(),
            rtype: TYPE_SRV,
            rclass: CLASS_IN,
            cache_flush: true,
            ttl,
            rdata,
        }
    }

    fn txt_record(&self, instance: &WireName, ttl: u32) -> DnsRecord {
        DnsRecord {
            name: instance.clone(),
            rtype: TYPE_TXT,
            rclass: CLASS_IN,
            cache_flush: true,
            ttl,
            rdata: vec![0u8], // empty TXT per RFC 6763 section 6.1
        }
    }

    fn ptr_record(&self, owner: &WireName, target: &WireName, ttl: u32) -> DnsRecord {
        DnsRecord {
            name: owner.clone(),
            rtype: TYPE_PTR,
            rclass: CLASS_IN,
            cache_flush: false, // PTR records are shared
            ttl,
            rdata: target.clone(),
        }
    }

    fn push_service_records(
        &self,
        out: &mut Vec<DnsRecord>,
        service_type: &str,
        port: u16,
        ttl: u32,
    ) {
        let Some(host_wire) = encode_name(&self.fqdn()) else {
            return;
        };
        let Some(meta_wire) = encode_name(SERVICES_META_NAME) else {
            return;
        };
        let Some(svc_wire) = encode_name(service_type) else {
            return;
        };
        let Some(inst_wire) = encode_name(&format!("{}.{service_type}", self.active_label()))
        else {
            return;
        };
        out.push(self.ptr_record(&meta_wire, &svc_wire, ttl));
        out.push(self.ptr_record(&svc_wire, &inst_wire, ttl));
        out.push(self.srv_record(&inst_wire, &host_wire, port, ttl));
        out.push(self.txt_record(&inst_wire, ttl));
    }

    fn all_announcement_records(&self, goodbye: bool) -> Vec<DnsRecord> {
        let Some(ip) = self.ip else {
            return Vec::new();
        };
        let Some(host_wire) = encode_name(&self.fqdn()) else {
            return Vec::new();
        };
        let host_ttl = if goodbye { 0 } else { self.settings.host_ttl };
        let svc_ttl = if goodbye {
            0
        } else {
            self.settings.service_ttl
        };
        let mut out = vec![self.host_a_record(&host_wire, ip, host_ttl)];
        if !goodbye {
            out.push(self.host_nsec_record(&host_wire, host_ttl));
        }
        if self.services.ssh {
            self.push_service_records(&mut out, SSH_SERVICE_TYPE, self.settings.ssh_port, svc_ttl);
        }
        if self.services.rfb {
            self.push_service_records(&mut out, RFB_SERVICE_TYPE, self.settings.rfb_port, svc_ttl);
        }
        out
    }

    fn records_for_question(
        &self,
        q: &DnsQuestion,
        ip: Ipv4Addr,
        host_wire: &WireName,
    ) -> (Vec<DnsRecord>, Vec<DnsRecord>) {
        let mut ans = Vec::new();
        let mut add = Vec::new();

        // Hostname A / AAAA / ANY query.
        if q.name == *host_wire {
            if matches!(q.qtype, TYPE_A | TYPE_ANY) {
                ans.push(self.host_a_record(host_wire, ip, self.settings.host_ttl));
                add.push(self.host_nsec_record(host_wire, self.settings.host_ttl));
            } else if q.qtype == TYPE_AAAA {
                ans.push(self.host_nsec_record(host_wire, self.settings.host_ttl));
            }
            return (ans, add);
        }

        // Service type enumeration (_services._dns-sd._udp.local).
        if let Some(meta_wire) = encode_name(SERVICES_META_NAME)
            && q.name == meta_wire
            && matches!(q.qtype, TYPE_PTR | TYPE_ANY)
        {
            if self.services.ssh
                && let Some(svc) = encode_name(SSH_SERVICE_TYPE)
            {
                ans.push(self.ptr_record(&meta_wire, &svc, self.settings.service_ttl));
            }
            if self.services.rfb
                && let Some(svc) = encode_name(RFB_SERVICE_TYPE)
            {
                ans.push(self.ptr_record(&meta_wire, &svc, self.settings.service_ttl));
            }
            return (ans, add);
        }

        // Individual service types and instances (_ssh._tcp.local, _rfb._tcp.local).
        let active_list = [
            (self.services.ssh, SSH_SERVICE_TYPE, self.settings.ssh_port),
            (self.services.rfb, RFB_SERVICE_TYPE, self.settings.rfb_port),
        ];
        for (enabled, svc_type, port) in active_list {
            if !enabled {
                continue;
            }
            let (Some(svc_wire), Some(inst_wire)) = (
                encode_name(svc_type),
                encode_name(&format!("{}.{svc_type}", self.active_label())),
            ) else {
                continue;
            };
            if q.name == svc_wire && matches!(q.qtype, TYPE_PTR | TYPE_ANY) {
                ans.push(self.ptr_record(&svc_wire, &inst_wire, self.settings.service_ttl));
                add.push(self.srv_record(&inst_wire, host_wire, port, self.settings.service_ttl));
                add.push(self.txt_record(&inst_wire, self.settings.service_ttl));
                add.push(self.host_a_record(host_wire, ip, self.settings.host_ttl));
            } else if q.name == inst_wire {
                if matches!(q.qtype, TYPE_SRV | TYPE_ANY) {
                    ans.push(self.srv_record(
                        &inst_wire,
                        host_wire,
                        port,
                        self.settings.service_ttl,
                    ));
                    add.push(self.host_a_record(host_wire, ip, self.settings.host_ttl));
                }
                if matches!(q.qtype, TYPE_TXT | TYPE_ANY) {
                    ans.push(self.txt_record(&inst_wire, self.settings.service_ttl));
                }
            }
        }

        (ans, add)
    }
}

fn push_dedup(dst: &mut Vec<DnsRecord>, items: Vec<DnsRecord>) {
    for rec in items {
        if !dst
            .iter()
            .any(|e| e.name == rec.name && e.rtype == rec.rtype && e.rdata == rec.rdata)
        {
            dst.push(rec);
        }
    }
}

fn is_known_answer(ours: &DnsRecord, known: &[DnsRecord]) -> bool {
    known.iter().any(|k| {
        k.name == ours.name
            && k.rtype == ours.rtype
            && k.rclass == ours.rclass
            && k.rdata == ours.rdata
            && k.ttl >= ours.ttl / 2
    })
}

/// Test helper building a single-question A query packet.
#[cfg(test)]
pub fn build_test_query_a(id: u16, wire: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for w in [id, 0, 1, 0, 0, 0] {
        out.extend_from_slice(&w.to_be_bytes());
    }
    out.extend_from_slice(wire);
    out.extend_from_slice(&TYPE_A.to_be_bytes());
    out.extend_from_slice(&(CLASS_IN | TOP_BIT).to_be_bytes());
    out
}

fn is_on_link(src: Ipv4Addr, our_ip: Ipv4Addr, prefix: u8) -> bool {
    if src.is_link_local() {
        return true;
    }
    #[cfg(test)]
    if src.is_loopback() {
        return true;
    }
    if !(1..=32).contains(&prefix) {
        return false;
    }
    let mask = if prefix == 32 {
        u32::MAX
    } else {
        !((1u32 << (32 - prefix)) - 1)
    };
    (u32::from(src) & mask) == (u32::from(our_ip) & mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NetdConfig;

    fn build_query(id: u16, name: &str, qtype: u16, qu: bool) -> Vec<u8> {
        let wire = encode_name(name).unwrap();
        let mut out = Vec::new();
        for w in [id, 0, 1, 0, 0, 0] {
            out.extend_from_slice(&w.to_be_bytes());
        }
        out.extend_from_slice(&wire);
        out.extend_from_slice(&qtype.to_be_bytes());
        let cls = if qu { CLASS_IN | TOP_BIT } else { CLASS_IN };
        out.extend_from_slice(&cls.to_be_bytes());
        out
    }

    fn drive_to_running(r: &mut MdnsResponder, start_ns: u64) -> u64 {
        let mut now = start_ns;
        for _ in 0..8 {
            let _ = r.tick(now);
            if r.state() == MdnsState::Running {
                return now;
            }
            if let Some(next) = r.next_deadline_ns() {
                now = next;
            }
        }
        panic!("responder did not reach Running state");
    }

    #[test]
    fn probes_announces_and_answers_both_multicast_and_legacy_unicast() {
        let cfg = NetdConfig::default().mdns;
        let mut r = MdnsResponder::new(cfg, "ferrite-pi");
        let ip = Ipv4Addr::new(192, 0, 2, 10);
        r.set_address(Some(ip), 1_000_000_000);
        assert_eq!(r.state(), MdnsState::Probing);

        let now = drive_to_running(&mut r, 1_000_000_000);
        assert_eq!(r.fqdn(), "ferrite-pi.local");

        // Standard multicast query from port 5353.
        let q = build_query(0, "FERRITE-PI.local", TYPE_A, false);
        let peer_mdns = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 20), 5353);
        let sends = r.handle_packet(peer_mdns, &q, now);
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].dest, SocketAddrV4::new(MDNS_MULTICAST_IP, 5353));
        let parsed = DnsMessage::parse(&sends[0].payload).unwrap();
        assert!(parsed.is_response);
        assert_eq!(parsed.id, 0);
        assert_eq!(parsed.questions.len(), 0);
        assert_eq!(parsed.answers[0].rtype, TYPE_A);
        assert_eq!(parsed.answers[0].rdata, [192, 0, 2, 10]);
        assert!(parsed.answers[0].cache_flush);

        // Legacy unicast query from ephemeral port (matches fe_ulib::net::lookup_host!).
        let q_legacy = build_query(0x4321, "ferrite-pi.local", TYPE_A, true);
        let peer_ephemeral = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 20), 49152);
        let sends = r.handle_packet(peer_ephemeral, &q_legacy, now);
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].dest, peer_ephemeral);
        let parsed = DnsMessage::parse(&sends[0].payload).unwrap();
        assert_eq!(parsed.id, 0x4321);
        assert_eq!(parsed.questions.len(), 1);
        assert_eq!(parsed.answers[0].rdata, [192, 0, 2, 10]);
        assert!(!parsed.answers[0].cache_flush);
        assert!(parsed.answers[0].ttl <= LEGACY_UNICAST_TTL);
    }

    #[test]
    fn resolves_name_conflicts_by_appending_number_and_tracks_services() {
        let cfg = NetdConfig::default().mdns;
        let mut r = MdnsResponder::new(cfg, "pi4");
        let ip = Ipv4Addr::new(192, 0, 2, 10);
        r.set_address(Some(ip), 1_000_000_000);
        let now = drive_to_running(&mut r, 1_000_000_000);
        assert_eq!(r.fqdn(), "pi4.local");

        // Another host claims pi4.local with a different IP -> conflict -> pi4-2.local.
        let conflict_rec = DnsRecord {
            name: encode_name("pi4.local").unwrap(),
            rtype: TYPE_A,
            rclass: CLASS_IN,
            cache_flush: true,
            ttl: 120,
            rdata: vec![192, 0, 2, 99],
        };
        let conflict_pkt = encode_response(0, None, &[conflict_rec], &[], false);
        let peer = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 99), 5353);
        let _ = r.handle_packet(peer, &conflict_pkt, now);
        assert_eq!(r.fqdn(), "pi4-2.local");
        assert_eq!(r.state(), MdnsState::Probing);
        assert_eq!(r.status().conflicts, 1);

        let now = drive_to_running(&mut r, now + PROBE_INTERVAL_NS);

        // Enable _ssh._tcp and _rfb._tcp services and verify DNS-SD responses.
        let _ = r.set_services(
            ActiveServices {
                ssh: true,
                rfb: true,
            },
            now,
        );
        let now = drive_to_running(&mut r, now);

        let q_ssh = build_query(0, "_ssh._tcp.local", TYPE_PTR, false);
        let sends = r.handle_packet(peer, &q_ssh, now);
        assert_eq!(sends.len(), 1);
        let parsed = DnsMessage::parse(&sends[0].payload).unwrap();
        assert_eq!(parsed.answers.len(), 1);
        assert_eq!(parsed.answers[0].rtype, TYPE_PTR);
        assert_eq!(
            parsed.answers[0].rdata,
            encode_name("pi4-2._ssh._tcp.local").unwrap()
        );

        let q_rfb = build_query(0, "_rfb._tcp.local", TYPE_PTR, false);
        let sends = r.handle_packet(peer, &q_rfb, now);
        assert_eq!(sends.len(), 1);
        let parsed = DnsMessage::parse(&sends[0].payload).unwrap();
        assert_eq!(
            parsed.answers[0].rdata,
            encode_name("pi4-2._rfb._tcp.local").unwrap()
        );

        // Address change emits goodbye for old address and announces new address.
        let sends = r.set_address(Some(Ipv4Addr::new(192, 0, 2, 55)), now);
        assert_eq!(sends.len(), 1);
        let bye = DnsMessage::parse(&sends[0].payload).unwrap();
        assert_eq!(bye.answers[0].ttl, 0);
        let sends = r.tick(now);
        let ann = DnsMessage::parse(&sends[0].payload).unwrap();
        assert_eq!(ann.answers[0].rdata, [192, 0, 2, 55]);
    }

    #[test]
    fn rejects_pointer_loops_truncations_and_hostile_dns_packets() {
        // Pointer loop, forward pointer, header pointer and invalid label-type bits.
        let mut hdr_loop = vec![0u8; DNS_HEADER_LEN];
        hdr_loop.extend_from_slice(&[0xC0, 12]);
        assert_eq!(decode_name(&hdr_loop, 12), None);
        let mut fwd_ptr = vec![0u8; DNS_HEADER_LEN];
        fwd_ptr.extend_from_slice(&[0xC0, 14, 0xC0, 12]);
        assert_eq!(decode_name(&fwd_ptr, 14), None);
        let mut self_loop = vec![0u8; DNS_HEADER_LEN];
        self_loop.extend_from_slice(&[1, b'a', 0xC0, 12]);
        assert_eq!(decode_name(&self_loop, 12), None);
        let mut bad_bits = vec![0u8; DNS_HEADER_LEN];
        bad_bits.extend_from_slice(&[0x40, 0]);
        assert_eq!(decode_name(&bad_bits, 12), None);

        // Claimed 65535 questions rejected cleanly.
        let mut giant = [0u8; 12];
        giant[4] = 0xFF;
        giant[5] = 0xFF;
        assert_eq!(DnsMessage::parse(&giant), None);

        // Every truncation of a valid query is rejected.
        let q = build_query(1, "ferrite.local", TYPE_A, false);
        for cut in 0..q.len() {
            assert_eq!(DnsMessage::parse(&q[..cut]), None, "cut at {cut}");
        }

        // Random mutations never panic.
        let cfg = NetdConfig::default().mdns;
        let mut r = MdnsResponder::new(cfg, "ferrite");
        r.set_address(Some(Ipv4Addr::new(192, 0, 2, 10)), 0);
        let now = drive_to_running(&mut r, 0);
        let peer = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 20), 5353);
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..10_000 {
            let mut pkt = q.clone();
            for _ in 0..4 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let idx = (state as usize) % pkt.len();
                pkt[idx] = (state >> 28) as u8;
            }
            let _ = r.handle_packet(peer, &pkt, now);
        }
    }

    #[test]
    fn rejects_compression_pointers_into_dns_header() {
        // 12-byte DNS header whose leading bytes look like a valid label "a\0",
        // followed at offset 12 by a compression pointer to offset 0 or offset 11.
        let mut msg = vec![1u8, b'a', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xC0, 0x00];
        assert_eq!(
            decode_name(&msg, 12),
            None,
            "compression pointer into header offset 0 must be rejected"
        );
        msg[13] = 11;
        assert_eq!(
            decode_name(&msg, 12),
            None,
            "compression pointer into header offset 11 must be rejected"
        );
        // Valid backward pointer to offset 12 (start of question section) must still decode.
        let mut valid = vec![0u8; 12];
        valid.extend_from_slice(&[1, b'a', 0, 0xC0, 12]);
        assert_eq!(decode_name(&valid, 15), Some((vec![1, b'a', 0], 17)));
    }

    #[test]
    fn enforces_multicast_repeat_interval_unicast_rate_limit_on_link_and_conflict_backoff() {
        let cfg = NetdConfig::default().mdns;
        let mut r = MdnsResponder::new(cfg, "pi4");
        let ip = Ipv4Addr::new(192, 0, 2, 10);
        r.set_address(Some(ip), 1_000_000_000);
        let mut now = drive_to_running(&mut r, 1_000_000_000);
        // Advance 2 s past announcements so multicast repeat window starts clean.
        now += 2 * NS_PER_SEC;

        let on_link_peer = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 20), 5353);
        let off_link_peer = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 5), 5353);
        let link_local_peer = SocketAddrV4::new(Ipv4Addr::new(169, 254, 1, 5), 49152);
        let q = build_query(0, "pi4.local", TYPE_A, false);

        // 1. Off-link queries must be dropped completely.
        assert!(
            r.handle_packet(off_link_peer, &q, now).is_empty(),
            "off-link mDNS query must be ignored"
        );

        // 2. RFC 6762 section 6: multicast repeat interval >= 1 s per record.
        assert_eq!(r.handle_packet(on_link_peer, &q, now).len(), 1);
        assert!(
            r.handle_packet(on_link_peer, &q, now + 500_000_000)
                .is_empty(),
            "multicast repeat within 1 s must be suppressed"
        );
        assert_eq!(
            r.handle_packet(on_link_peer, &q, now + NS_PER_SEC).len(),
            1,
            "multicast reply should resume after 1 s"
        );

        // 3. Link-local peer is accepted for unicast, and unicast replies are token-bucket rate limited.
        now += 2 * NS_PER_SEC;
        let q_legacy = build_query(0x1111, "pi4.local", TYPE_A, true);
        let mut answered = 0usize;
        for i in 0..40 {
            let sends = r.handle_packet(link_local_peer, &q_legacy, now + i * 1_000_000);
            if !sends.is_empty() {
                answered += 1;
            }
        }
        assert!(
            answered < 40,
            "rapid unicast flood must be rate-limited by token bucket (answered={answered})"
        );
        assert!(answered >= 1);

        // 4. Off-link conflict response must be ignored (no rename!).
        let fqdn_before = r.fqdn();
        let conflict_rec = DnsRecord {
            name: encode_name(&fqdn_before).unwrap(),
            rtype: TYPE_A,
            rclass: CLASS_IN,
            cache_flush: true,
            ttl: 120,
            rdata: vec![198, 51, 100, 5],
        };
        let off_conflict = encode_response(0, None, &[conflict_rec], &[], false);
        assert!(
            r.handle_packet(off_link_peer, &off_conflict, now)
                .is_empty()
        );
        assert_eq!(
            r.fqdn(),
            fqdn_before,
            "off-link conflict must not rename host"
        );

        // 5. RFC 6762 section 8.1: 15 on-link conflicts within 10 s trigger >= 5 s cooldown.
        let mut t = now + 5 * NS_PER_SEC;
        let mut last_sends = Vec::new();
        for _ in 0..15 {
            let cur_fqdn = r.fqdn();
            let rec = DnsRecord {
                name: encode_name(&cur_fqdn).unwrap(),
                rtype: TYPE_A,
                rclass: CLASS_IN,
                cache_flush: true,
                ttl: 120,
                rdata: vec![192, 0, 2, 99],
            };
            let pkt = encode_response(0, None, &[rec], &[], false);
            last_sends = r.handle_packet(on_link_peer, &pkt, t);
            t += 100_000_000; // 100 ms apart -> 15 conflicts in 1.5 s
        }
        let trigger_t = t - 100_000_000;
        assert!(
            last_sends.is_empty(),
            "15th conflict in 10 s must enter cooldown without immediate probe"
        );
        let next_due = r.next_deadline_ns().expect("cooldown deadline must be set");
        assert!(
            next_due >= trigger_t + 5 * NS_PER_SEC,
            "RFC 6762 section 8.1 cooldown must be >= 5 s (got {} ns)",
            next_due.saturating_sub(trigger_t)
        );
    }

    #[test]
    fn unicast_token_bucket_caps_burst_after_long_idle_gap() {
        let cfg = NetdConfig::default().mdns;
        let mut r = MdnsResponder::new(cfg, "pi4");
        r.set_address(Some(Ipv4Addr::new(192, 0, 2, 10)), 1_000_000_000);
        let mut now = drive_to_running(&mut r, 1_000_000_000);
        now += 2 * NS_PER_SEC;

        let link_local_peer = SocketAddrV4::new(Ipv4Addr::new(169, 254, 1, 5), 49152);
        let q_legacy = build_query(0x2222, "pi4.local", TYPE_A, true);

        // Prime unicast_last_refill_ns with one query, then remain idle for 1 hour.
        assert_eq!(r.handle_packet(link_local_peer, &q_legacy, now).len(), 1);
        now += 3600 * NS_PER_SEC;

        // A 40-packet burst over 39 ms must emit at most UNICAST_BUCKET_CAPACITY (20) replies.
        let mut answered = 0usize;
        for i in 0..40 {
            let sends = r.handle_packet(link_local_peer, &q_legacy, now + i * 1_000_000);
            if !sends.is_empty() {
                answered += 1;
            }
        }
        assert!(
            answered <= 20,
            "40-packet burst after 1-hour idle gap must emit at most 20 replies (got {answered})"
        );
        assert_eq!(answered, 20);
    }
}
