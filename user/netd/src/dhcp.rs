//! Pure-Rust RFC 2131 DHCPv4 wire codec and lease state machine.
//!
//! Every incoming datagram is treated as hostile: packet lengths, option
//! bounds, subnet masks, IPv4 host addresses, transaction IDs and hardware
//! addresses are validated before any state transition occurs.

use core::net::{Ipv4Addr, SocketAddrV4};

use fe_ulib::prelude::*;

use crate::config::{
    MAX_DNS_SERVERS, is_usable_unicast, is_valid_dns_ip, is_valid_domain_name, is_valid_gateway,
    is_valid_host_ip, netmask_to_prefix,
};

/// Standard DHCP client UDP port (RFC 2131).
pub const DHCP_CLIENT_PORT: u16 = 68;
/// Standard DHCP server UDP port (RFC 2131).
pub const DHCP_SERVER_PORT: u16 = 67;

const BOOTREQUEST: u8 = 1;
const BOOTREPLY: u8 = 2;
const HTYPE_ETHERNET: u8 = 1;
const HLEN_ETHERNET: u8 = 6;
const FLAG_BROADCAST: u16 = 0x8000;
const MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];

/// Minimum valid DHCPv4 message length (236-byte fixed header + 4-byte cookie).
pub const MIN_DHCP_LEN: usize = 240;
/// Maximum accepted DHCPv4 datagram length.
pub const MAX_DHCP_LEN: usize = 1500;
/// Maximum TLV options parsed per packet to bound CPU work on hostile frames.
const MAX_OPTIONS: usize = 128;

const OPT_PAD: u8 = 0;
const OPT_SUBNET_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_HOSTNAME: u8 = 12;
const OPT_DOMAIN_NAME: u8 = 15;
const OPT_NTP_SERVERS: u8 = 42;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_LEASE_TIME: u8 = 51;
const OPT_MSG_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_PARAM_REQ_LIST: u8 = 55;
const OPT_MAX_MSG_SIZE: u8 = 57;
const OPT_RENEWAL_TIME: u8 = 58;
const OPT_REBINDING_TIME: u8 = 59;
const OPT_END: u8 = 255;

const MIN_LEASE_SECS: u64 = 60;
const MAX_LEASE_SECS: u64 = 30 * 86_400;
const INITIAL_BACKOFF_SECS: u64 = 4;
const MAX_BACKOFF_SECS: u64 = 64;
const MAX_REQUEST_RETRIES: u32 = 5;
const NS_PER_SEC: u64 = 1_000_000_000;

/// DHCPv4 message type (option 53).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    /// Client broadcast to locate servers.
    Discover = 1,
    /// Server response with configuration offer.
    Offer = 2,
    /// Client request for offered or existing lease.
    Request = 3,
    /// Client declining a conflicting address.
    Decline = 4,
    /// Server committing configuration parameters.
    Ack = 5,
    /// Server rejecting client address request.
    Nak = 6,
    /// Client relinquishing address.
    Release = 7,
}

impl MessageType {
    fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Discover),
            2 => Some(Self::Offer),
            3 => Some(Self::Request),
            4 => Some(Self::Decline),
            5 => Some(Self::Ack),
            6 => Some(Self::Nak),
            7 => Some(Self::Release),
            _ => None,
        }
    }
}

/// Errors returned while validating an untrusted DHCPv4 packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DhcpParseError {
    /// Datagram shorter than 240 bytes or longer than 1500 bytes.
    BadLength,
    /// Packet is not a BOOTP Ethernet reply (`op != 2` or `htype/hlen` mismatch).
    NotEthernetReply,
    /// Missing RFC 2131 magic cookie (`99.130.83.99`).
    BadMagicCookie,
    /// Option TLV extended past packet end or exceeded option count limit.
    MalformedOptions,
    /// Missing or invalid option 53 (DHCP message type).
    MissingMessageType,
    /// Server identifier (option 54) missing or not a valid unicast IPv4.
    InvalidServerId,
    /// Assigned address (`yiaddr`) or subnet mask is invalid.
    InvalidAddress,
}

/// Validated DHCPv4 reply parsed from wire bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DhcpReply {
    /// Transaction identifier echoed by the server.
    pub xid: u32,
    /// Client hardware address echoed by the server.
    pub chaddr: [u8; 6],
    /// Assigned IPv4 address (`yiaddr`).
    pub yiaddr: Ipv4Addr,
    /// DHCP message type (Offer, Ack or Nak).
    pub msg_type: MessageType,
    /// Server identifier from option 54.
    pub server_id: Ipv4Addr,
    /// Subnet prefix length derived from option 1 (defaults to 24 if absent on Offer/Ack).
    pub prefix: u8,
    /// First valid gateway on the assigned subnet (option 3).
    pub gateway: Option<Ipv4Addr>,
    /// Validated DNS servers (option 6, capped at [`MAX_DNS_SERVERS`]).
    pub dns: Vec<Ipv4Addr>,
    /// Optional validated domain name (option 15).
    pub domain_name: Option<String>,
    /// Validated NTP servers (option 42, capped at 4).
    pub ntp_servers: Vec<Ipv4Addr>,
    /// Lease duration in seconds (option 51, clamped).
    pub lease_secs: u64,
    /// Optional T1 renewal duration in seconds (option 58).
    pub t1_secs: Option<u64>,
    /// Optional T2 rebinding duration in seconds (option 59).
    pub t2_secs: Option<u64>,
}

impl DhcpReply {
    /// Parse and strictly validate an untrusted DHCPv4 reply datagram.
    pub fn parse(buf: &[u8]) -> Result<Self, DhcpParseError> {
        if buf.len() < MIN_DHCP_LEN || buf.len() > MAX_DHCP_LEN {
            return Err(DhcpParseError::BadLength);
        }
        if buf[0] != BOOTREPLY || buf[1] != HTYPE_ETHERNET || buf[2] != HLEN_ETHERNET {
            return Err(DhcpParseError::NotEthernetReply);
        }
        if buf[236..240] != MAGIC_COOKIE {
            return Err(DhcpParseError::BadMagicCookie);
        }

        let xid = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let yiaddr = Ipv4Addr::new(buf[16], buf[17], buf[18], buf[19]);
        let mut chaddr = [0u8; 6];
        chaddr.copy_from_slice(&buf[28..34]);

        let mut msg_type: Option<MessageType> = None;
        let mut server_id: Option<Ipv4Addr> = None;
        let mut subnet_mask: Option<Ipv4Addr> = None;
        let mut routers: Vec<Ipv4Addr> = Vec::new();
        let mut dns: Vec<Ipv4Addr> = Vec::new();
        let mut ntp_servers: Vec<Ipv4Addr> = Vec::new();
        let mut domain_name: Option<String> = None;
        let mut lease_secs: Option<u64> = None;
        let mut t1_secs: Option<u64> = None;
        let mut t2_secs: Option<u64> = None;

        let mut pos = 240usize;
        let mut count = 0usize;
        while pos < buf.len() {
            let code = buf[pos];
            pos += 1;
            if code == OPT_PAD {
                continue;
            }
            if code == OPT_END {
                break;
            }
            count += 1;
            if count > MAX_OPTIONS {
                return Err(DhcpParseError::MalformedOptions);
            }
            let len = usize::from(*buf.get(pos).ok_or(DhcpParseError::MalformedOptions)?);
            pos += 1;
            let end = pos
                .checked_add(len)
                .ok_or(DhcpParseError::MalformedOptions)?;
            let data = buf.get(pos..end).ok_or(DhcpParseError::MalformedOptions)?;
            pos = end;

            match code {
                OPT_MSG_TYPE => {
                    if len != 1 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    msg_type = MessageType::from_byte(data[0]);
                }
                OPT_SERVER_ID => {
                    if len != 4 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    server_id = Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
                }
                OPT_SUBNET_MASK => {
                    if len != 4 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    subnet_mask = Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
                }
                OPT_ROUTER => {
                    if len == 0 || len % 4 != 0 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    for chunk in data.as_chunks::<4>().0 {
                        routers.push(Ipv4Addr::from(*chunk));
                    }
                }
                OPT_DNS => {
                    if len == 0 || len % 4 != 0 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    for chunk in data.as_chunks::<4>().0 {
                        let ip = Ipv4Addr::from(*chunk);
                        if is_valid_dns_ip(ip) && !dns.contains(&ip) && dns.len() < MAX_DNS_SERVERS
                        {
                            dns.push(ip);
                        }
                    }
                }
                OPT_NTP_SERVERS => {
                    if len == 0 || len % 4 != 0 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    for chunk in data.as_chunks::<4>().0 {
                        let ip = Ipv4Addr::from(*chunk);
                        if is_usable_unicast(ip)
                            && !ntp_servers.contains(&ip)
                            && ntp_servers.len() < 4
                        {
                            ntp_servers.push(ip);
                        }
                    }
                }
                OPT_DOMAIN_NAME => {
                    let trimmed = match data.iter().position(|&b| b == 0) {
                        Some(z) => &data[..z],
                        None => data,
                    };
                    if let Ok(s) = core::str::from_utf8(trimmed) {
                        let s = s.trim();
                        if is_valid_domain_name(s) {
                            domain_name = Some(s.to_string());
                        }
                    }
                }
                OPT_LEASE_TIME => {
                    if len != 4 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    let raw = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    if raw == 0 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    lease_secs = Some(u64::from(raw));
                }
                OPT_RENEWAL_TIME => {
                    if len != 4 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    let raw = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    t1_secs = Some(u64::from(raw));
                }
                OPT_REBINDING_TIME => {
                    if len != 4 {
                        return Err(DhcpParseError::MalformedOptions);
                    }
                    let raw = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    t2_secs = Some(u64::from(raw));
                }
                _ => {}
            }
        }

        let msg_type = msg_type.ok_or(DhcpParseError::MissingMessageType)?;
        let server_id = server_id.ok_or(DhcpParseError::InvalidServerId)?;
        if !is_usable_unicast(server_id) {
            return Err(DhcpParseError::InvalidServerId);
        }

        let mut prefix = 24u8;
        let mut gateway = None;
        if matches!(msg_type, MessageType::Offer | MessageType::Ack) {
            if let Some(mask) = subnet_mask {
                prefix = netmask_to_prefix(mask).ok_or(DhcpParseError::InvalidAddress)?;
            }
            if !is_valid_host_ip(yiaddr, prefix) {
                return Err(DhcpParseError::InvalidAddress);
            }
            gateway = routers
                .into_iter()
                .find(|&gw| is_valid_gateway(gw, yiaddr, prefix));
        }

        let lease_secs = if matches!(msg_type, MessageType::Offer | MessageType::Ack) {
            lease_secs
                .ok_or(DhcpParseError::MalformedOptions)?
                .clamp(MIN_LEASE_SECS, MAX_LEASE_SECS)
        } else {
            lease_secs.map_or(0, |s| s.clamp(MIN_LEASE_SECS, MAX_LEASE_SECS))
        };

        Ok(Self {
            xid,
            chaddr,
            yiaddr,
            msg_type,
            server_id,
            prefix,
            gateway,
            dns,
            domain_name,
            ntp_servers,
            lease_secs,
            t1_secs,
            t2_secs,
        })
    }
}

/// Parameters used to encode a DHCPv4 client packet.
#[derive(Debug, Clone, Copy)]
pub struct ClientPacketParams<'a> {
    /// DHCP message type (`Discover`, `Request`, or `Release`).
    pub msg_type: MessageType,
    /// Transaction identifier.
    pub xid: u32,
    /// Client Ethernet MAC address.
    pub mac: [u8; 6],
    /// Current client IPv4 address (`ciaddr`).
    pub ciaddr: Ipv4Addr,
    /// Optional requested IPv4 address (option 50).
    pub requested_ip: Option<Ipv4Addr>,
    /// Optional server identifier (option 54).
    pub server_id: Option<Ipv4Addr>,
    /// Optional client hostname (option 12).
    pub hostname: Option<&'a str>,
    /// Whether to set the BOOTP broadcast flag.
    pub broadcast: bool,
}

/// Build a DHCPv4 client packet (`DISCOVER`, `REQUEST` or `RELEASE`).
pub fn encode_client_packet(p: &ClientPacketParams<'_>) -> Vec<u8> {
    let mut pkt = vec![0u8; 240];
    pkt[0] = BOOTREQUEST;
    pkt[1] = HTYPE_ETHERNET;
    pkt[2] = HLEN_ETHERNET;
    pkt[4..8].copy_from_slice(&p.xid.to_be_bytes());
    if p.broadcast {
        pkt[10..12].copy_from_slice(&FLAG_BROADCAST.to_be_bytes());
    }
    pkt[12..16].copy_from_slice(&p.ciaddr.octets());
    pkt[28..34].copy_from_slice(&p.mac);
    pkt[236..240].copy_from_slice(&MAGIC_COOKIE);

    // Option 53: DHCP Message Type.
    pkt.extend_from_slice(&[OPT_MSG_TYPE, 1, p.msg_type as u8]);

    // Option 57: Max DHCP Message Size (1472 bytes).
    if matches!(p.msg_type, MessageType::Discover | MessageType::Request) {
        pkt.extend_from_slice(&[OPT_MAX_MSG_SIZE, 2, 0x05, 0xC0]);
    }

    if let Some(req) = p.requested_ip {
        pkt.push(OPT_REQUESTED_IP);
        pkt.push(4);
        pkt.extend_from_slice(&req.octets());
    }
    if let Some(sid) = p.server_id {
        pkt.push(OPT_SERVER_ID);
        pkt.push(4);
        pkt.extend_from_slice(&sid.octets());
    }
    if let Some(host) = p.hostname.filter(|h| !h.is_empty() && h.len() <= 63)
        && matches!(p.msg_type, MessageType::Discover | MessageType::Request)
    {
        pkt.push(OPT_HOSTNAME);
        pkt.push(host.len() as u8);
        pkt.extend_from_slice(host.as_bytes());
    }
    if matches!(p.msg_type, MessageType::Discover | MessageType::Request) {
        let params = [
            OPT_SUBNET_MASK,
            OPT_ROUTER,
            OPT_DNS,
            OPT_DOMAIN_NAME,
            OPT_NTP_SERVERS,
            OPT_LEASE_TIME,
            OPT_RENEWAL_TIME,
            OPT_REBINDING_TIME,
        ];
        pkt.push(OPT_PARAM_REQ_LIST);
        pkt.push(params.len() as u8);
        pkt.extend_from_slice(&params);
    }

    pkt.push(OPT_END);
    // Pad to 300 bytes for compatibility with strict BOOTP relays.
    if pkt.len() < 300 {
        pkt.resize(300, 0);
    }
    pkt
}

/// Active DHCPv4 lease with computed renewal (T1), rebinding (T2) and expiry times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DhcpLease {
    /// Leased IPv4 address.
    pub ip: Ipv4Addr,
    /// Subnet prefix length.
    pub prefix: u8,
    /// Optional default gateway.
    pub gateway: Option<Ipv4Addr>,
    /// DNS servers provided by the lease.
    pub dns: Vec<Ipv4Addr>,
    /// Optional search domain provided by the lease.
    pub domain_name: Option<String>,
    /// Optional NTP servers provided by option 42.
    pub ntp_servers: Vec<Ipv4Addr>,
    /// Issuing DHCP server identifier.
    pub server_id: Ipv4Addr,
    /// Lease duration in seconds.
    pub lease_secs: u64,
    /// Monotonic timestamp (ns) when lease was acquired or renewed.
    pub obtained_ns: u64,
    /// Monotonic timestamp (ns) to enter `Renewing` (T1).
    pub t1_ns: u64,
    /// Monotonic timestamp (ns) to enter `Rebinding` (T2).
    pub t2_ns: u64,
    /// Monotonic timestamp (ns) when lease expires.
    pub expires_ns: u64,
}

impl DhcpLease {
    fn from_reply(reply: &DhcpReply, now_ns: u64) -> Self {
        let lease = reply.lease_secs;
        let default_t1 = lease / 2;
        let default_t2 = lease.saturating_mul(7) / 8;
        let t1 = reply
            .t1_secs
            .filter(|&v| v > 0 && v < lease)
            .unwrap_or(default_t1);
        let t2 = reply
            .t2_secs
            .filter(|&v| v > t1 && v < lease)
            .unwrap_or(default_t2.max(t1.saturating_add(1)).min(lease));
        Self {
            ip: reply.yiaddr,
            prefix: reply.prefix,
            gateway: reply.gateway,
            dns: reply.dns.clone(),
            domain_name: reply.domain_name.clone(),
            ntp_servers: reply.ntp_servers.clone(),
            server_id: reply.server_id,
            lease_secs: lease,
            obtained_ns: now_ns,
            t1_ns: now_ns.saturating_add(t1.saturating_mul(NS_PER_SEC)),
            t2_ns: now_ns.saturating_add(t2.saturating_mul(NS_PER_SEC)),
            expires_ns: now_ns.saturating_add(lease.saturating_mul(NS_PER_SEC)),
        }
    }
}

/// DHCPv4 client state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DhcpState {
    /// Interface carrier is down.
    LinkDown,
    /// Ready to initiate discovery.
    Init,
    /// Sent DISCOVER, waiting for OFFER.
    Selecting,
    /// Sent REQUEST for offered lease, waiting for ACK/NAK.
    Requesting,
    /// Holding a valid lease until T1.
    Bound,
    /// Unicast renewal in progress between T1 and T2.
    Renewing,
    /// Broadcast rebinding in progress between T2 and lease expiry.
    Rebinding,
}

impl DhcpState {
    /// Short plain status string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LinkDown => "link-down",
            Self::Init => "init",
            Self::Selecting => "selecting",
            Self::Requesting => "requesting",
            Self::Bound => "bound",
            Self::Renewing => "renewing",
            Self::Rebinding => "rebinding",
        }
    }
}

/// Side effect produced by [`DhcpClient`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DhcpAction {
    /// Transmit a DHCPv4 datagram to `dest`.
    SendPacket {
        /// Destination address (`255.255.255.255:67` or unicast `server_id:67`).
        dest: SocketAddrV4,
        /// Encoded DHCPv4 message.
        payload: Vec<u8>,
    },
    /// Apply a newly acquired or renewed lease to the interface.
    ApplyLease(DhcpLease),
    /// Remove the current lease because it expired, was NAKed or link went down.
    ClearLease,
}

/// RFC 2131 DHCPv4 client state machine.
#[derive(Clone, Debug)]
pub struct DhcpClient {
    mac: [u8; 6],
    hostname: String,
    state: DhcpState,
    xid: u32,
    offered_ip: Option<Ipv4Addr>,
    offered_server: Option<Ipv4Addr>,
    lease: Option<DhcpLease>,
    next_action_ns: Option<u64>,
    backoff_secs: u64,
    request_retries: u32,
    malformed_packets: u64,
}

impl DhcpClient {
    /// Create a new DHCPv4 client starting in [`DhcpState::LinkDown`].
    pub fn new(mac: [u8; 6], hostname: String) -> Self {
        Self {
            mac,
            hostname,
            state: DhcpState::LinkDown,
            xid: 0,
            offered_ip: None,
            offered_server: None,
            lease: None,
            next_action_ns: None,
            backoff_secs: INITIAL_BACKOFF_SECS,
            request_retries: 0,
            malformed_packets: 0,
        }
    }

    /// Update hardware MAC address if interface metadata changed.
    pub fn set_mac(&mut self, mac: [u8; 6]) {
        self.mac = mac;
    }

    /// Update the hostname sent in option 12.
    pub fn set_hostname(&mut self, hostname: String) {
        self.hostname = hostname;
    }

    /// Current state.
    pub fn state(&self) -> DhcpState {
        self.state
    }

    /// Active lease, if bound, renewing or rebinding.
    pub fn lease(&self) -> Option<&DhcpLease> {
        self.lease.as_ref()
    }

    /// Count of rejected malformed packets.
    pub fn malformed_packets(&self) -> u64 {
        self.malformed_packets
    }

    /// Next monotonic timestamp (ns) when [`Self::tick`] should be invoked.
    pub fn next_deadline_ns(&self) -> Option<u64> {
        match self.state {
            DhcpState::LinkDown => None,
            DhcpState::Bound => self.lease.as_ref().map(|l| l.t1_ns),
            _ => self.next_action_ns,
        }
    }

    /// Notify the client that the link came up.
    pub fn on_link_up(&mut self, now_ns: u64) {
        self.lease = None;
        self.state = DhcpState::Init;
        self.offered_ip = None;
        self.offered_server = None;
        self.backoff_secs = INITIAL_BACKOFF_SECS;
        self.request_retries = 0;
        self.next_action_ns = Some(now_ns);
    }

    /// Notify the client that the link went down.
    pub fn on_link_down(&mut self) -> Vec<DhcpAction> {
        let had_lease = self.lease.take().is_some();
        self.state = DhcpState::LinkDown;
        self.offered_ip = None;
        self.offered_server = None;
        self.next_action_ns = None;
        self.backoff_secs = INITIAL_BACKOFF_SECS;
        self.request_retries = 0;
        if had_lease {
            vec![DhcpAction::ClearLease]
        } else {
            Vec::new()
        }
    }

    /// Build a `DHCPRELEASE` datagram for graceful shutdown if a lease is active.
    pub fn build_release(&mut self, rand_u64: u64) -> Option<(SocketAddrV4, Vec<u8>)> {
        let lease = self.lease.take()?;
        let xid = next_xid(rand_u64, self.xid);
        self.xid = xid;
        self.state = DhcpState::Init;
        let pkt = encode_client_packet(&ClientPacketParams {
            msg_type: MessageType::Release,
            xid,
            mac: self.mac,
            ciaddr: lease.ip,
            requested_ip: None,
            server_id: Some(lease.server_id),
            hostname: None,
            broadcast: false,
        });
        Some((SocketAddrV4::new(lease.server_id, DHCP_SERVER_PORT), pkt))
    }

    /// Advance DHCP timers and emit any outbound packets or lease transitions.
    pub fn tick(&mut self, now_ns: u64, rand_u64: u64) -> Vec<DhcpAction> {
        let mut actions = Vec::new();
        let broadcast = SocketAddrV4::new(Ipv4Addr::BROADCAST, DHCP_SERVER_PORT);

        match self.state {
            DhcpState::LinkDown => {}
            DhcpState::Init => {
                if self.next_action_ns.is_some_and(|t| now_ns < t) {
                    return actions;
                }
                self.xid = next_xid(rand_u64, self.xid);
                self.offered_ip = None;
                self.offered_server = None;
                self.backoff_secs = INITIAL_BACKOFF_SECS;
                self.request_retries = 0;
                let pkt = encode_client_packet(&ClientPacketParams {
                    msg_type: MessageType::Discover,
                    xid: self.xid,
                    mac: self.mac,
                    ciaddr: Ipv4Addr::UNSPECIFIED,
                    requested_ip: None,
                    server_id: None,
                    hostname: Some(&self.hostname),
                    broadcast: true,
                });
                self.state = DhcpState::Selecting;
                self.next_action_ns = Some(add_backoff(now_ns, self.backoff_secs, rand_u64));
                self.backoff_secs = (self.backoff_secs * 2).min(MAX_BACKOFF_SECS);
                actions.push(DhcpAction::SendPacket {
                    dest: broadcast,
                    payload: pkt,
                });
            }
            DhcpState::Selecting => {
                if self.next_action_ns.is_some_and(|t| now_ns < t) {
                    return actions;
                }
                let pkt = encode_client_packet(&ClientPacketParams {
                    msg_type: MessageType::Discover,
                    xid: self.xid,
                    mac: self.mac,
                    ciaddr: Ipv4Addr::UNSPECIFIED,
                    requested_ip: None,
                    server_id: None,
                    hostname: Some(&self.hostname),
                    broadcast: true,
                });
                self.next_action_ns = Some(add_backoff(now_ns, self.backoff_secs, rand_u64));
                self.backoff_secs = (self.backoff_secs * 2).min(MAX_BACKOFF_SECS);
                actions.push(DhcpAction::SendPacket {
                    dest: broadcast,
                    payload: pkt,
                });
            }
            DhcpState::Requesting => {
                if self.next_action_ns.is_some_and(|t| now_ns < t) {
                    return actions;
                }
                if self.request_retries >= MAX_REQUEST_RETRIES {
                    self.state = DhcpState::Init;
                    self.offered_ip = None;
                    self.offered_server = None;
                    self.backoff_secs = INITIAL_BACKOFF_SECS;
                    self.next_action_ns = Some(now_ns);
                    return self.tick(now_ns, rand_u64);
                }
                if let (Some(req_ip), Some(sid)) = (self.offered_ip, self.offered_server) {
                    self.request_retries += 1;
                    let pkt = encode_client_packet(&ClientPacketParams {
                        msg_type: MessageType::Request,
                        xid: self.xid,
                        mac: self.mac,
                        ciaddr: Ipv4Addr::UNSPECIFIED,
                        requested_ip: Some(req_ip),
                        server_id: Some(sid),
                        hostname: Some(&self.hostname),
                        broadcast: true,
                    });
                    self.next_action_ns = Some(add_backoff(now_ns, self.backoff_secs, rand_u64));
                    self.backoff_secs = (self.backoff_secs * 2).min(MAX_BACKOFF_SECS);
                    actions.push(DhcpAction::SendPacket {
                        dest: broadcast,
                        payload: pkt,
                    });
                } else {
                    self.state = DhcpState::Init;
                    self.next_action_ns = Some(now_ns);
                }
            }
            DhcpState::Bound => {
                let Some(lease) = self.lease.clone() else {
                    self.state = DhcpState::Init;
                    self.next_action_ns = Some(now_ns);
                    return actions;
                };
                if now_ns >= lease.expires_ns {
                    self.lease = None;
                    self.state = DhcpState::Init;
                    self.next_action_ns = Some(now_ns);
                    actions.push(DhcpAction::ClearLease);
                    return actions;
                }
                if now_ns >= lease.t2_ns {
                    self.enter_rebinding(now_ns, rand_u64, &lease, &mut actions);
                } else if now_ns >= lease.t1_ns {
                    self.xid = next_xid(rand_u64, self.xid);
                    self.state = DhcpState::Renewing;
                    let pkt = encode_client_packet(&ClientPacketParams {
                        msg_type: MessageType::Request,
                        xid: self.xid,
                        mac: self.mac,
                        ciaddr: lease.ip,
                        requested_ip: None,
                        server_id: None,
                        hostname: Some(&self.hostname),
                        broadcast: false,
                    });
                    self.next_action_ns = Some(half_remaining_deadline(now_ns, lease.t2_ns));
                    actions.push(DhcpAction::SendPacket {
                        dest: SocketAddrV4::new(lease.server_id, DHCP_SERVER_PORT),
                        payload: pkt,
                    });
                }
            }
            DhcpState::Renewing => {
                let Some(lease) = self.lease.clone() else {
                    self.state = DhcpState::Init;
                    self.next_action_ns = Some(now_ns);
                    return actions;
                };
                if now_ns >= lease.expires_ns {
                    self.lease = None;
                    self.state = DhcpState::Init;
                    self.next_action_ns = Some(now_ns);
                    actions.push(DhcpAction::ClearLease);
                } else if now_ns >= lease.t2_ns {
                    self.enter_rebinding(now_ns, rand_u64, &lease, &mut actions);
                } else if self.next_action_ns.is_none_or(|t| now_ns >= t) {
                    let pkt = encode_client_packet(&ClientPacketParams {
                        msg_type: MessageType::Request,
                        xid: self.xid,
                        mac: self.mac,
                        ciaddr: lease.ip,
                        requested_ip: None,
                        server_id: None,
                        hostname: Some(&self.hostname),
                        broadcast: false,
                    });
                    self.next_action_ns = Some(half_remaining_deadline(now_ns, lease.t2_ns));
                    actions.push(DhcpAction::SendPacket {
                        dest: SocketAddrV4::new(lease.server_id, DHCP_SERVER_PORT),
                        payload: pkt,
                    });
                }
            }
            DhcpState::Rebinding => {
                let Some(lease) = self.lease.clone() else {
                    self.state = DhcpState::Init;
                    self.next_action_ns = Some(now_ns);
                    return actions;
                };
                if now_ns >= lease.expires_ns {
                    self.lease = None;
                    self.state = DhcpState::Init;
                    self.backoff_secs = INITIAL_BACKOFF_SECS;
                    self.next_action_ns = Some(now_ns);
                    actions.push(DhcpAction::ClearLease);
                } else if self.next_action_ns.is_none_or(|t| now_ns >= t) {
                    let pkt = encode_client_packet(&ClientPacketParams {
                        msg_type: MessageType::Request,
                        xid: self.xid,
                        mac: self.mac,
                        ciaddr: lease.ip,
                        requested_ip: None,
                        server_id: None,
                        hostname: Some(&self.hostname),
                        broadcast: true,
                    });
                    self.next_action_ns = Some(half_remaining_deadline(now_ns, lease.expires_ns));
                    actions.push(DhcpAction::SendPacket {
                        dest: broadcast,
                        payload: pkt,
                    });
                }
            }
        }
        actions
    }

    fn enter_rebinding(
        &mut self,
        now_ns: u64,
        rand_u64: u64,
        lease: &DhcpLease,
        actions: &mut Vec<DhcpAction>,
    ) {
        self.xid = next_xid(rand_u64, self.xid);
        self.state = DhcpState::Rebinding;
        let pkt = encode_client_packet(&ClientPacketParams {
            msg_type: MessageType::Request,
            xid: self.xid,
            mac: self.mac,
            ciaddr: lease.ip,
            requested_ip: None,
            server_id: None,
            hostname: Some(&self.hostname),
            broadcast: true,
        });
        self.next_action_ns = Some(half_remaining_deadline(now_ns, lease.expires_ns));
        actions.push(DhcpAction::SendPacket {
            dest: SocketAddrV4::new(Ipv4Addr::BROADCAST, DHCP_SERVER_PORT),
            payload: pkt,
        });
    }

    /// Handle an untrusted incoming DHCPv4 reply datagram.
    pub fn handle_packet(&mut self, now_ns: u64, buf: &[u8], rand_u64: u64) -> Vec<DhcpAction> {
        let reply = match DhcpReply::parse(buf) {
            Ok(r) => r,
            Err(_) => {
                self.malformed_packets = self.malformed_packets.saturating_add(1);
                return Vec::new();
            }
        };
        if reply.xid != self.xid || reply.chaddr != self.mac {
            return Vec::new();
        }

        let mut actions = Vec::new();
        let broadcast = SocketAddrV4::new(Ipv4Addr::BROADCAST, DHCP_SERVER_PORT);

        match (self.state, reply.msg_type) {
            (DhcpState::Selecting, MessageType::Offer) => {
                self.offered_ip = Some(reply.yiaddr);
                self.offered_server = Some(reply.server_id);
                self.state = DhcpState::Requesting;
                self.backoff_secs = INITIAL_BACKOFF_SECS;
                self.request_retries = 1;
                let pkt = encode_client_packet(&ClientPacketParams {
                    msg_type: MessageType::Request,
                    xid: self.xid,
                    mac: self.mac,
                    ciaddr: Ipv4Addr::UNSPECIFIED,
                    requested_ip: Some(reply.yiaddr),
                    server_id: Some(reply.server_id),
                    hostname: Some(&self.hostname),
                    broadcast: true,
                });
                self.next_action_ns = Some(add_backoff(now_ns, self.backoff_secs, rand_u64));
                self.backoff_secs = (self.backoff_secs * 2).min(MAX_BACKOFF_SECS);
                actions.push(DhcpAction::SendPacket {
                    dest: broadcast,
                    payload: pkt,
                });
            }
            (DhcpState::Requesting, MessageType::Ack) => {
                if self.offered_server != Some(reply.server_id)
                    || self.offered_ip != Some(reply.yiaddr)
                {
                    return actions;
                }
                let lease = DhcpLease::from_reply(&reply, now_ns);
                self.state = DhcpState::Bound;
                self.next_action_ns = Some(lease.t1_ns);
                self.lease = Some(lease.clone());
                actions.push(DhcpAction::ApplyLease(lease));
            }
            (DhcpState::Requesting, MessageType::Nak) => {
                if self.offered_server != Some(reply.server_id) {
                    return actions;
                }
                self.offered_ip = None;
                self.offered_server = None;
                self.state = DhcpState::Init;
                self.backoff_secs = INITIAL_BACKOFF_SECS;
                self.next_action_ns = Some(now_ns.saturating_add(2 * NS_PER_SEC));
            }
            (DhcpState::Renewing, MessageType::Ack) => {
                if !self
                    .lease
                    .as_ref()
                    .is_some_and(|l| l.server_id == reply.server_id && l.ip == reply.yiaddr)
                {
                    return actions;
                }
                let lease = DhcpLease::from_reply(&reply, now_ns);
                self.state = DhcpState::Bound;
                self.next_action_ns = Some(lease.t1_ns);
                self.lease = Some(lease.clone());
                actions.push(DhcpAction::ApplyLease(lease));
            }
            (DhcpState::Rebinding, MessageType::Ack) => {
                let lease = DhcpLease::from_reply(&reply, now_ns);
                self.state = DhcpState::Bound;
                self.next_action_ns = Some(lease.t1_ns);
                self.lease = Some(lease.clone());
                actions.push(DhcpAction::ApplyLease(lease));
            }
            (DhcpState::Renewing, MessageType::Nak) => {
                if !self
                    .lease
                    .as_ref()
                    .is_some_and(|l| l.server_id == reply.server_id)
                {
                    return actions;
                }
                self.lease = None;
                self.offered_ip = None;
                self.offered_server = None;
                self.state = DhcpState::Init;
                self.backoff_secs = INITIAL_BACKOFF_SECS;
                self.next_action_ns = Some(now_ns.saturating_add(NS_PER_SEC));
                actions.push(DhcpAction::ClearLease);
            }
            (DhcpState::Rebinding, MessageType::Nak) => {
                self.lease = None;
                self.offered_ip = None;
                self.offered_server = None;
                self.state = DhcpState::Init;
                self.backoff_secs = INITIAL_BACKOFF_SECS;
                self.next_action_ns = Some(now_ns.saturating_add(NS_PER_SEC));
                actions.push(DhcpAction::ClearLease);
            }
            _ => {}
        }

        actions
    }
}

fn next_xid(rand_u64: u64, prev: u32) -> u32 {
    let candidate = (rand_u64 as u32) ^ ((rand_u64 >> 32) as u32);
    if candidate == 0 || candidate == prev {
        prev.wrapping_add(0x9E37_79B9).max(1)
    } else {
        candidate
    }
}

fn add_backoff(now_ns: u64, secs: u64, rand_u64: u64) -> u64 {
    // Small positive jitter in [0, 500 ms] to desynchronize retries without spinning.
    let jitter_ns = (rand_u64 % 500).saturating_mul(1_000_000);
    now_ns
        .saturating_add(secs.saturating_mul(NS_PER_SEC))
        .saturating_add(jitter_ns)
}

fn half_remaining_deadline(now_ns: u64, target_ns: u64) -> u64 {
    let rem = target_ns.saturating_sub(now_ns);
    let step = (rem / 2).clamp(4 * NS_PER_SEC, 60 * NS_PER_SEC);
    now_ns.saturating_add(step).min(target_ns)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0x02, 0xFE, 0x00, 0x01, 0x02, 0x03];
    const SERVER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    const CLIENT_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 40);

    #[allow(clippy::too_many_arguments)]
    fn make_server_reply(
        xid: u32,
        mac: [u8; 6],
        msg_type: MessageType,
        yiaddr: Ipv4Addr,
        server_id: Ipv4Addr,
        lease_secs: u32,
        dns: &[Ipv4Addr],
        ntp: &[Ipv4Addr],
    ) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[0] = BOOTREPLY;
        p[1] = HTYPE_ETHERNET;
        p[2] = HLEN_ETHERNET;
        p[4..8].copy_from_slice(&xid.to_be_bytes());
        p[16..20].copy_from_slice(&yiaddr.octets());
        p[28..34].copy_from_slice(&mac);
        p[236..240].copy_from_slice(&MAGIC_COOKIE);

        p.extend_from_slice(&[OPT_MSG_TYPE, 1, msg_type as u8]);
        p.push(OPT_SERVER_ID);
        p.push(4);
        p.extend_from_slice(&server_id.octets());
        if matches!(msg_type, MessageType::Offer | MessageType::Ack) {
            p.extend_from_slice(&[OPT_SUBNET_MASK, 4, 255, 255, 255, 0]);
            p.push(OPT_ROUTER);
            p.push(4);
            p.extend_from_slice(&server_id.octets());
            if !dns.is_empty() {
                p.push(OPT_DNS);
                p.push((dns.len() * 4) as u8);
                for ip in dns {
                    p.extend_from_slice(&ip.octets());
                }
            }
            if !ntp.is_empty() {
                p.push(OPT_NTP_SERVERS);
                p.push((ntp.len() * 4) as u8);
                for ip in ntp {
                    p.extend_from_slice(&ip.octets());
                }
            }
            p.extend_from_slice(&[OPT_DOMAIN_NAME, 11]);
            p.extend_from_slice(b"lab.example");
            p.push(OPT_LEASE_TIME);
            p.push(4);
            p.extend_from_slice(&lease_secs.to_be_bytes());
        }
        p.push(OPT_END);
        p
    }

    fn extract_xid(pkt: &[u8]) -> u32 {
        u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]])
    }

    #[test]
    fn full_lease_renew_rebind_and_expiry_lifecycle() {
        let mut client = DhcpClient::new(MAC, String::from("ferrite-pi"));
        assert_eq!(client.state(), DhcpState::LinkDown);

        // Link up -> Discover.
        let t0 = 10 * NS_PER_SEC;
        client.on_link_up(t0);
        let actions = client.tick(t0, 0x1122_3344_5566_7788);
        assert_eq!(client.state(), DhcpState::Selecting);
        let DhcpAction::SendPacket { dest, payload } = &actions[0] else {
            panic!("expected DISCOVER packet");
        };
        assert_eq!(*dest, SocketAddrV4::new(Ipv4Addr::BROADCAST, 67));
        let xid = extract_xid(payload);

        // Offer -> Request.
        let offer = make_server_reply(
            xid,
            MAC,
            MessageType::Offer,
            CLIENT_IP,
            SERVER,
            120,
            &[Ipv4Addr::new(192, 0, 2, 53)],
            &[Ipv4Addr::new(192, 0, 2, 123)],
        );
        let actions = client.handle_packet(t0 + NS_PER_SEC, &offer, 123);
        assert_eq!(client.state(), DhcpState::Requesting);
        assert!(matches!(
            actions.as_slice(),
            [DhcpAction::SendPacket { .. }]
        ));

        // Ack -> Bound.
        let ack_time = t0 + 2 * NS_PER_SEC;
        let ack = make_server_reply(
            xid,
            MAC,
            MessageType::Ack,
            CLIENT_IP,
            SERVER,
            120,
            &[Ipv4Addr::new(192, 0, 2, 53)],
            &[Ipv4Addr::new(192, 0, 2, 123)],
        );
        let actions = client.handle_packet(ack_time, &ack, 456);
        assert_eq!(client.state(), DhcpState::Bound);
        let DhcpAction::ApplyLease(lease) = &actions[0] else {
            panic!("expected ApplyLease");
        };
        assert_eq!(lease.ip, CLIENT_IP);
        assert_eq!(lease.prefix, 24);
        assert_eq!(lease.gateway, Some(SERVER));
        assert_eq!(lease.dns, vec![Ipv4Addr::new(192, 0, 2, 53)]);
        assert_eq!(lease.ntp_servers, vec![Ipv4Addr::new(192, 0, 2, 123)]);
        assert_eq!(lease.domain_name.as_deref(), Some("lab.example"));

        // T1 (60 s) -> Renewing (unicast to server).
        let t1 = lease.t1_ns;
        let actions = client.tick(t1, 789);
        assert_eq!(client.state(), DhcpState::Renewing);
        let DhcpAction::SendPacket { dest, payload } = &actions[0] else {
            panic!("expected unicast renewal REQUEST");
        };
        assert_eq!(*dest, SocketAddrV4::new(SERVER, 67));
        let renew_xid = extract_xid(payload);
        assert_ne!(renew_xid, xid);

        // Renew succeeds with ACK -> returns to Bound with extended expiry.
        let renew_ack = make_server_reply(
            renew_xid,
            MAC,
            MessageType::Ack,
            CLIENT_IP,
            SERVER,
            120,
            &[Ipv4Addr::new(192, 0, 2, 53)],
            &[],
        );
        let actions = client.handle_packet(t1 + NS_PER_SEC, &renew_ack, 999);
        assert_eq!(client.state(), DhcpState::Bound);
        assert!(matches!(actions.as_slice(), [DhcpAction::ApplyLease(_)]));
        let lease2 = client.lease().unwrap().clone();

        // Advance straight to T2 (no server answer during Renewing) -> Rebinding (broadcast).
        let actions = client.tick(lease2.t1_ns, 1001);
        assert_eq!(client.state(), DhcpState::Renewing);
        assert_eq!(actions.len(), 1);
        let actions = client.tick(lease2.t2_ns, 1002);
        assert_eq!(client.state(), DhcpState::Rebinding);
        let DhcpAction::SendPacket { dest, .. } = &actions[0] else {
            panic!("expected broadcast rebind REQUEST");
        };
        assert_eq!(*dest, SocketAddrV4::new(Ipv4Addr::BROADCAST, 67));

        // Expiry -> ClearLease and return to Init.
        let actions = client.tick(lease2.expires_ns, 1003);
        assert_eq!(actions, vec![DhcpAction::ClearLease]);
        assert_eq!(client.state(), DhcpState::Init);
        assert!(client.lease().is_none());
    }

    #[test]
    fn nak_and_link_down_up_recovery_clear_lease_and_rediscover() {
        let mut client = DhcpClient::new(MAC, String::from("pi4"));
        let t0 = 5 * NS_PER_SEC;
        client.on_link_up(t0);
        let actions = client.tick(t0, 42);
        let DhcpAction::SendPacket { payload, .. } = &actions[0] else {
            panic!("expected DISCOVER");
        };
        let xid = extract_xid(payload);
        let offer = make_server_reply(
            xid,
            MAC,
            MessageType::Offer,
            CLIENT_IP,
            SERVER,
            120,
            &[],
            &[],
        );
        client.handle_packet(t0 + NS_PER_SEC, &offer, 43);
        let ack = make_server_reply(xid, MAC, MessageType::Ack, CLIENT_IP, SERVER, 120, &[], &[]);
        client.handle_packet(t0 + 2 * NS_PER_SEC, &ack, 44);
        assert_eq!(client.state(), DhcpState::Bound);

        // Renew -> server sends NAK -> lease cleared immediately.
        let t1 = client.lease().unwrap().t1_ns;
        let actions = client.tick(t1, 45);
        let DhcpAction::SendPacket { payload, .. } = &actions[0] else {
            panic!("expected renew");
        };
        let rxid = extract_xid(payload);
        let nak = make_server_reply(
            rxid,
            MAC,
            MessageType::Nak,
            Ipv4Addr::UNSPECIFIED,
            SERVER,
            0,
            &[],
            &[],
        );
        let actions = client.handle_packet(t1 + NS_PER_SEC, &nak, 46);
        assert_eq!(actions, vec![DhcpAction::ClearLease]);
        assert_eq!(client.state(), DhcpState::Init);

        // Link down during Init -> LinkDown; link up restarts discovery cleanly.
        assert!(client.on_link_down().is_empty());
        assert_eq!(client.state(), DhcpState::LinkDown);
        client.on_link_up(t1 + 5 * NS_PER_SEC);
        let actions = client.tick(t1 + 5 * NS_PER_SEC, 47);
        assert_eq!(client.state(), DhcpState::Selecting);
        assert_eq!(actions.len(), 1);
    }

    #[test]
    fn rejects_malformed_truncated_and_hostile_dhcp_packets() {
        // Truncated packet.
        assert_eq!(
            DhcpReply::parse(&[0u8; 100]),
            Err(DhcpParseError::BadLength)
        );
        // Oversized packet.
        assert_eq!(
            DhcpReply::parse(&vec![0u8; MAX_DHCP_LEN + 1]),
            Err(DhcpParseError::BadLength)
        );

        let valid = make_server_reply(
            0x1234_5678,
            MAC,
            MessageType::Offer,
            CLIENT_IP,
            SERVER,
            300,
            &[],
            &[],
        );
        assert!(DhcpReply::parse(&valid).is_ok());

        // Bad magic cookie.
        let mut bad_cookie = valid.clone();
        bad_cookie[236] = 0;
        assert_eq!(
            DhcpReply::parse(&bad_cookie),
            Err(DhcpParseError::BadMagicCookie)
        );

        // Option length past end of buffer.
        let mut trunc_opt = vec![0u8; 244];
        trunc_opt[0] = BOOTREPLY;
        trunc_opt[1] = HTYPE_ETHERNET;
        trunc_opt[2] = HLEN_ETHERNET;
        trunc_opt[236..240].copy_from_slice(&MAGIC_COOKIE);
        trunc_opt[240] = OPT_SERVER_ID;
        trunc_opt[241] = 200; // past end
        assert_eq!(
            DhcpReply::parse(&trunc_opt),
            Err(DhcpParseError::MalformedOptions)
        );

        // Multicast yiaddr rejected.
        let bad_ip = make_server_reply(
            0x1234_5678,
            MAC,
            MessageType::Offer,
            Ipv4Addr::new(224, 0, 0, 1),
            SERVER,
            300,
            &[],
            &[],
        );
        assert_eq!(
            DhcpReply::parse(&bad_ip),
            Err(DhcpParseError::InvalidAddress)
        );

        // Random mutations never panic.
        let mut state = 0xDEAD_BEEF_CAFE_BABEu64;
        let mut client = DhcpClient::new(MAC, String::from("pi"));
        client.on_link_up(NS_PER_SEC);
        let _ = client.tick(NS_PER_SEC, 7);
        for _ in 0..5_000 {
            let mut pkt = valid.clone();
            for _ in 0..4 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let idx = (state as usize) % pkt.len();
                pkt[idx] = (state >> 24) as u8;
            }
            let _ = client.handle_packet(2 * NS_PER_SEC, &pkt, state);
        }
    }

    #[test]
    fn validates_lease_option_and_requesting_renewing_server_and_yiaddr() {
        // 1. Missing Option 51 on Offer and Ack -> MalformedOptions.
        let build_without_lease = |msg_type: MessageType| {
            let mut p = vec![0u8; 240];
            p[0] = BOOTREPLY;
            p[1] = HTYPE_ETHERNET;
            p[2] = HLEN_ETHERNET;
            p[4..8].copy_from_slice(&0x1234u32.to_be_bytes());
            p[16..20].copy_from_slice(&CLIENT_IP.octets());
            p[28..34].copy_from_slice(&MAC);
            p[236..240].copy_from_slice(&MAGIC_COOKIE);
            p.extend_from_slice(&[OPT_MSG_TYPE, 1, msg_type as u8]);
            p.push(OPT_SERVER_ID);
            p.push(4);
            p.extend_from_slice(&SERVER.octets());
            p.extend_from_slice(&[OPT_SUBNET_MASK, 4, 255, 255, 255, 0]);
            p.push(OPT_END);
            p
        };
        assert_eq!(
            DhcpReply::parse(&build_without_lease(MessageType::Offer)),
            Err(DhcpParseError::MalformedOptions)
        );
        assert_eq!(
            DhcpReply::parse(&build_without_lease(MessageType::Ack)),
            Err(DhcpParseError::MalformedOptions)
        );

        // 2. Option 51 with raw == 0 on Offer and Ack -> MalformedOptions.
        let zero_offer = make_server_reply(
            0x1234,
            MAC,
            MessageType::Offer,
            CLIENT_IP,
            SERVER,
            0,
            &[],
            &[],
        );
        assert_eq!(
            DhcpReply::parse(&zero_offer),
            Err(DhcpParseError::MalformedOptions)
        );
        let zero_ack = make_server_reply(
            0x1234,
            MAC,
            MessageType::Ack,
            CLIENT_IP,
            SERVER,
            0,
            &[],
            &[],
        );
        assert_eq!(
            DhcpReply::parse(&zero_ack),
            Err(DhcpParseError::MalformedOptions)
        );

        // 3. Requesting state rejects wrong yiaddr on Ack and wrong server_id on Nak.
        let mut client = DhcpClient::new(MAC, String::from("pi4"));
        let t0 = 10 * NS_PER_SEC;
        client.on_link_up(t0);
        let actions = client.tick(t0, 0xABCD);
        let DhcpAction::SendPacket { payload, .. } = &actions[0] else {
            panic!("expected DISCOVER");
        };
        let xid = extract_xid(payload);
        let offer = make_server_reply(
            xid,
            MAC,
            MessageType::Offer,
            CLIENT_IP,
            SERVER,
            120,
            &[],
            &[],
        );
        let _ = client.handle_packet(t0 + NS_PER_SEC, &offer, 1);
        assert_eq!(client.state(), DhcpState::Requesting);

        let wrong_ip_ack = make_server_reply(
            xid,
            MAC,
            MessageType::Ack,
            Ipv4Addr::new(192, 0, 2, 99),
            SERVER,
            120,
            &[],
            &[],
        );
        assert!(
            client
                .handle_packet(t0 + 2 * NS_PER_SEC, &wrong_ip_ack, 2)
                .is_empty()
        );
        assert_eq!(client.state(), DhcpState::Requesting);

        let rogue_server = Ipv4Addr::new(192, 0, 2, 250);
        let wrong_srv_nak = make_server_reply(
            xid,
            MAC,
            MessageType::Nak,
            Ipv4Addr::UNSPECIFIED,
            rogue_server,
            0,
            &[],
            &[],
        );
        assert!(
            client
                .handle_packet(t0 + 2 * NS_PER_SEC, &wrong_srv_nak, 3)
                .is_empty()
        );
        assert_eq!(client.state(), DhcpState::Requesting);

        // Matching Ack moves to Bound.
        let good_ack =
            make_server_reply(xid, MAC, MessageType::Ack, CLIENT_IP, SERVER, 120, &[], &[]);
        let _ = client.handle_packet(t0 + 3 * NS_PER_SEC, &good_ack, 4);
        assert_eq!(client.state(), DhcpState::Bound);

        // 4. Renewing state rejects wrong server_id on Ack/Nak and wrong yiaddr on Ack.
        let t1 = client.lease().unwrap().t1_ns;
        let actions = client.tick(t1, 5);
        let DhcpAction::SendPacket { payload, .. } = &actions[0] else {
            panic!("expected renew REQUEST");
        };
        let rxid = extract_xid(payload);
        assert_eq!(client.state(), DhcpState::Renewing);

        let bad_renew_srv_ack = make_server_reply(
            rxid,
            MAC,
            MessageType::Ack,
            CLIENT_IP,
            rogue_server,
            120,
            &[],
            &[],
        );
        assert!(
            client
                .handle_packet(t1 + NS_PER_SEC, &bad_renew_srv_ack, 6)
                .is_empty()
        );
        assert_eq!(client.state(), DhcpState::Renewing);

        let bad_renew_ip_ack = make_server_reply(
            rxid,
            MAC,
            MessageType::Ack,
            Ipv4Addr::new(192, 0, 2, 99),
            SERVER,
            120,
            &[],
            &[],
        );
        assert!(
            client
                .handle_packet(t1 + NS_PER_SEC, &bad_renew_ip_ack, 7)
                .is_empty()
        );
        assert_eq!(client.state(), DhcpState::Renewing);

        let bad_renew_nak = make_server_reply(
            rxid,
            MAC,
            MessageType::Nak,
            Ipv4Addr::UNSPECIFIED,
            rogue_server,
            0,
            &[],
            &[],
        );
        assert!(
            client
                .handle_packet(t1 + NS_PER_SEC, &bad_renew_nak, 8)
                .is_empty()
        );
        assert_eq!(client.state(), DhcpState::Renewing);

        // 5. on_link_up clears any previous lease.
        client.on_link_up(t1 + 2 * NS_PER_SEC);
        assert!(
            client.lease().is_none(),
            "on_link_up must clear stale self.lease"
        );
    }
}
